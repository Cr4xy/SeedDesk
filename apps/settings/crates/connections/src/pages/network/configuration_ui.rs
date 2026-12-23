//! Native configuration sheet with no business rules: widgets use stable owner/path/UUID+field keys
//! (never position or revision) across list moves, and pointer release never upgrades an obsolete
//! press-admitted action/revision.
//! Published keys escape ~ as ~~, shorten NM Settings/, ActiveConnection/ and Devices/ prefixes to
//! ~s, ~a and ~d, and overflow to network-overflow:N without altering internal keys or captured
//! actions.

use std::collections::{BTreeMap, BTreeSet};

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::text::{self as words, Align, Text};
use seeddesk_app_drawing::widget_source;
use seeddesk_app_services::file_question::{Answer, Asked};
use seeddesk_app_widgets::controls::{self, ButtonStyle, CheckBoxStyle, Look};
use seeddesk_app_widgets::field::Field;
use seeddesk_app_widgets::field_input;
use seeddesk_app_widgets::scroll_view::{Extent, ScrollView, Wheel};
use seeddesk_app_widgets::scrollbar::{self, Scrollbar};
use seeddesk_ui::{ButtonState, TextFieldModifiers};

use super::app::{App, Key};
use super::configuration as c;
use super::configuration_app::{Action, NewKind, WireGuardEdit};
use super::configuration_locale::Catalog;
use super::configuration_view::{
    BasicField, Confirmation, Control, Field as Input, FileSelection, FileTarget, HotspotField,
    InputTarget, InputValue, ProfileRow, ProfileView, View, WireGuardField,
};
use super::enterprise::Secret;
use super::geom::Rect;
use super::profile_state::{FieldId, FieldValue};
use super::proxy_preferences::ProxyField;
use super::widget::{
    Hierarchy, WidgetInteractionState, WidgetInventoryPayload, WidgetSource, WidgetValue,
};
use super::{inspect as page_inspect, theme, ui};

pub const SOURCE: WidgetSource = widget_source!(Definition);
const DRAW: WidgetSource = widget_source!(Draw);
const ACTION: WidgetSource = widget_source!(Action);

/// The words the toolbar button and the sheet's title both use.
pub const TITLE: &str = "Profiles and settings";

const CONFIRMATION: &str = "confirmation:message";
/// The footer holds at least this many lines, so that a reason that grows a line while the person
/// types moves nothing either.
const FOOTER_LINES: usize = 2;

fn column_width() -> i32 {
    seeddesk_ui::appearance::metric(760)
}
fn caption_width() -> i32 {
    seeddesk_ui::appearance::metric(230)
}

#[derive(Default)]
pub struct Panel {
    scroll: ScrollView,
    /// Only keys whose lossless spelling cannot be published directly.
    overflow: seeddesk_ui::inventory_identity::Identities,
    fields: BTreeMap<String, Field>,
    /// The secret fields whose characters are shown, until they change or the sheet is closed.
    shown: BTreeSet<String>,
    pub focused: Option<String>,
    hovered: Option<String>,
    pressed: Option<Item>,
    pointer: Option<(f64, f64)>,
    /// File Explorer is asking which file, for the file control named.
    asked: Option<(Asked, FileTarget)>,
    /// Something the sheet itself has to say: a refused edit, or why File
    /// Explorer could not ask.
    note: Option<String>,
    /// The part of the sheet a search asked for, shown again once the saved
    /// profiles above it have been read and have moved it, unless the person
    /// has begun using the sheet meanwhile.
    looked_for: Option<&'static str>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Heading,
    Plain,
    Muted,
    Failure,
}

enum Kind {
    Words(Tone, Vec<String>),
    Close,
    Button {
        action: Box<Action>,
        enabled: bool,
        reason: Option<String>,
        look: Look,
    },
    Row {
        action: Option<Box<Action>>,
        enabled: bool,
        reason: Option<String>,
        selected: bool,
        detail: String,
        failed: bool,
    },
    Entry {
        target: Box<InputTarget>,
        secret: bool,
        text: String,
        read_only: Option<String>,
    },
    Toggle {
        target: Box<InputTarget>,
        on: bool,
        read_only: Option<String>,
    },
    Choice {
        target: Box<InputTarget>,
        index: usize,
        chosen: bool,
        read_only: Option<String>,
    },
    File {
        target: FileTarget,
        shown: String,
        enabled: bool,
    },
    /// Shows or hides the characters of the secret field beside it.
    Reveal {
        entry: String,
        face: String,
        enabled: bool,
    },
}

struct Item {
    id: String,
    label: String,
    area: Rect,
    scrolled: bool,
    kind: Kind,
}

impl Item {
    fn role(&self) -> &'static str {
        match &self.kind {
            Kind::Words(Tone::Heading, _) => "heading",
            Kind::Words(..) if self.id == "configuration:status" => "label",
            Kind::Words(..) => "text",
            Kind::Close | Kind::Button { .. } | Kind::File { .. } | Kind::Reveal { .. } => "button",
            Kind::Row { .. } => "list-item",
            Kind::Entry { secret: true, .. } => "password-field",
            Kind::Entry { .. } => "text-field",
            Kind::Toggle { .. } => "checkbox",
            Kind::Choice { .. } => "radio",
        }
    }

    fn interactive(&self) -> bool {
        !matches!(self.kind, Kind::Words(..))
    }

    fn enabled(&self) -> bool {
        match &self.kind {
            Kind::Words(..) => false,
            Kind::Close => true,
            Kind::Button { enabled, .. }
            | Kind::Row { enabled, .. }
            | Kind::File { enabled, .. }
            | Kind::Reveal { enabled, .. } => *enabled,
            Kind::Entry { read_only, .. }
            | Kind::Toggle { read_only, .. }
            | Kind::Choice { read_only, .. } => read_only.is_none(),
        }
    }

    fn reason(&self) -> Option<&str> {
        match &self.kind {
            Kind::Button { reason, .. } | Kind::Row { reason, .. } => reason.as_deref(),
            Kind::Entry { read_only, .. }
            | Kind::Toggle { read_only, .. }
            | Kind::Choice { read_only, .. } => read_only.as_deref(),
            _ => None,
        }
    }

    fn editable_entry(&self) -> bool {
        matches!(
            self.kind,
            Kind::Entry {
                read_only: None,
                ..
            }
        )
    }
}

struct Laid {
    window: Rect,
    header: Rect,
    body: Rect,
    footer: Rect,
    footer_text: String,
    items: Vec<Item>,
    extent: Extent,
    bar: Scrollbar,
    offset: i32,
    /// The answer that withdraws a standing confirmation, which Escape gives.
    cancel: Option<String>,
}

impl Laid {
    fn visible(&self, item: &Item) -> Rect {
        if item.scrolled {
            item.area.intersect(self.body)
        } else {
            item.area
        }
    }

    fn reveal(&self, scroll: &mut ScrollView, item: &Item) -> bool {
        if !item.scrolled {
            return false;
        }
        let start = usize::try_from(item.area.y - self.body.y + self.offset).unwrap_or(0);
        let length = usize::try_from(item.area.height).unwrap_or(0);
        scroll.reveal(start, length, self.extent)
    }

    fn at(&self, x: f64, y: f64) -> Option<&Item> {
        self.items
            .iter()
            .find(|item| item.interactive() && self.visible(item).holds(x, y))
    }

    fn find(&self, id: &str) -> Option<&Item> {
        self.items.iter().find(|item| item.id == id)
    }
}

/// Lays the sheet out from top to bottom, in the body's own coordinates.
struct Builder<'a> {
    text: &'a Text,
    cat: Catalog,
    shown: Option<&'a BTreeSet<String>>,
    left: i32,
    width: i32,
    y: i32,
    flow: Option<i32>,
    items: Vec<Item>,
}

impl Builder<'_> {
    fn push(&mut self, id: String, label: String, area: Rect, kind: Kind) {
        self.items.push(Item {
            id,
            label,
            area,
            scrolled: true,
            kind,
        });
    }

    fn close_flow(&mut self) {
        if self.flow.take().is_some() {
            self.y += theme::button_height() + theme::role_gap();
        }
    }

    fn space(&mut self) {
        self.close_flow();
        self.y += theme::role_gap() * 2;
    }

    fn section(&mut self, id: impl Into<String>, title: &str) {
        self.space();
        self.words(id, title, Tone::Heading);
    }

    fn plain(&mut self, id: impl Into<String>, label: &str) {
        self.words(id, label, Tone::Plain);
    }

    fn muted(&mut self, id: impl Into<String>, label: &str) {
        self.words(id, label, Tone::Muted);
    }

    fn failure(&mut self, id: impl Into<String>, label: &str) {
        self.words(id, label, Tone::Failure);
    }

    fn words(&mut self, id: impl Into<String>, label: &str, tone: Tone) {
        self.close_flow();
        let (size, line) = if tone == Tone::Heading {
            (
                theme::title_size(),
                theme::title_size() as i32 + theme::role_gap() * 2,
            )
        } else {
            (theme::text_size(), theme::line_height())
        };
        let lines = words::wrap(self.text, label, self.width, size);
        let height = line * lines.len().max(1) as i32;
        let area = Rect::new(self.left, self.y, self.width, height);
        self.push(id.into(), label.into(), area, Kind::Words(tone, lines));
        self.y += height + theme::role_gap();
    }

    fn button(&mut self, id: String, label: String, kind: Kind) {
        let width = ui::button_width(self.text, &label).min(self.width).max(0);
        let mut x = self.flow.unwrap_or(self.left);
        if x > self.left && x + width > self.left + self.width {
            self.y += theme::button_height() + theme::role_gap();
            x = self.left;
        }
        let area = Rect::new(x, self.y, width, theme::button_height());
        self.push(id, label, area, kind);
        self.flow = Some(x + width + theme::role_gap());
    }

    fn control(&mut self, prefix: &str, label: String, control: Control) {
        let look = look(&control.action);
        let id = format!("{prefix}{}", action_id(&control.action));
        self.button(
            id,
            label,
            Kind::Button {
                action: Box::new(control.action),
                enabled: control.enabled,
                reason: control.reason,
                look,
            },
        );
    }

    fn btn(&mut self, control: Control) {
        let label = control.label.clone();
        self.control("", label, control);
    }

    fn btn_for(&mut self, app: &App, control: Control) {
        let label = control_label(app, &control);
        self.control("", label, control);
    }

    /// A question with its two answers. Answers the identity of the one that withdraws it.
    fn confirmation(&mut self, app: &App, question: Confirmation) -> String {
        self.failure(CONFIRMATION, &question.message);
        let cancel = format!("confirmation:{}", action_id(&question.cancel.action));
        let label = control_label(app, &question.confirm);
        self.control("confirmation:", label, question.confirm);
        let label = question.cancel.label.clone();
        self.control("confirmation:", label, question.cancel);
        cancel
    }

    fn captioned(&mut self, id: &str, label: &str, height: i32, trailing: i32) -> Rect {
        self.close_flow();
        let row = Rect::new(self.left, self.y, self.width, height);
        let (caption, rest) = row.split_left(caption_width().min(self.width / 3));
        self.push(
            format!("{id}.caption"),
            label.into(),
            caption,
            Kind::Words(Tone::Muted, vec![label.into()]),
        );
        let rest = rest.split_left(theme::role_gap().min(rest.width)).1;
        self.y += height + theme::role_gap();
        Rect::new(rest.x, rest.y, (rest.width - trailing).max(0), height)
    }

    fn input(&mut self, input: Input, trailing: Option<(String, Control)>) {
        let id = target_id(&input.target);
        match input.value {
            InputValue::Toggle(on) => {
                self.close_flow();
                let height = theme::field_height();
                let width = controls::check_box_width(self.text, &input.label, height);
                let area = Rect::new(self.left, self.y, width.min(self.width), height);
                self.push(
                    id,
                    input.label,
                    area,
                    Kind::Toggle {
                        target: Box::new(input.target),
                        on,
                        read_only: input.read_only,
                    },
                );
                self.y += height + theme::role_gap();
            }
            InputValue::Choice(chosen) => {
                let area = self.captioned(&id, &input.label, theme::button_height(), 0);
                let mut x = area.x;
                let mut top = area.y;
                for (index, choice) in input.choices.iter().enumerate() {
                    let width = ui::button_width(self.text, choice).min(area.width.max(0));
                    if x > area.x && x + width > area.right() {
                        x = area.x;
                        top += theme::button_height() + theme::role_gap();
                        self.y += theme::button_height() + theme::role_gap();
                    }
                    self.push(
                        format!("{id}={}", choice_key(&input.target, index)),
                        choice.clone(),
                        Rect::new(x, top, width, theme::button_height()),
                        Kind::Choice {
                            target: Box::new(input.target.clone()),
                            index,
                            chosen: index == chosen,
                            read_only: input.read_only.clone(),
                        },
                    );
                    x += width + theme::role_gap();
                }
            }
            InputValue::Text(_) | InputValue::Secret(_) => {
                let (secret, text) = match input.value {
                    InputValue::Secret(Secret(text)) => (true, text),
                    InputValue::Text(text) => (false, text),
                    _ => unreachable!(),
                };
                // Both words keep their room, so that pressing one moves nothing.
                let faces = [self.cat.text("Show"), self.cat.text("Hide")];
                let room = if secret {
                    faces
                        .iter()
                        .map(|face| ui::button_width(self.text, face))
                        .max()
                        .unwrap_or(0)
                        + theme::role_gap()
                } else {
                    trailing.as_ref().map_or(0, |(label, _)| {
                        ui::button_width(self.text, label) + theme::role_gap()
                    })
                };
                let area = self.captioned(&id, &input.label, theme::field_height(), room);
                let btn_area = Rect::new(
                    area.right() + theme::role_gap(),
                    area.y,
                    (room - theme::role_gap()).max(0),
                    area.height,
                );
                let reveal = secret.then(|| {
                    let shown = self.shown.is_some_and(|shown| shown.contains(&id));
                    let face = faces[usize::from(shown)].clone();
                    (
                        format!("{id}.show"),
                        format!("{face} · {}", input.label),
                        Kind::Reveal {
                            entry: id.clone(),
                            face,
                            enabled: input.read_only.is_none(),
                        },
                    )
                });
                self.push(
                    id,
                    input.label,
                    area,
                    Kind::Entry {
                        target: Box::new(input.target),
                        secret,
                        text,
                        read_only: input.read_only,
                    },
                );
                if let Some((id, label, kind)) = reveal {
                    self.push(id, label, btn_area, kind);
                } else if let Some((label, control)) = trailing {
                    self.push(
                        action_id(&control.action),
                        label,
                        btn_area,
                        Kind::Button {
                            look: look(&control.action),
                            action: Box::new(control.action),
                            enabled: control.enabled,
                            reason: control.reason,
                        },
                    );
                }
            }
        }
    }

    fn file(&mut self, id: String, file: FileSelection, cat: Catalog) {
        let current = file.current.display().to_string();
        let shown = if current.is_empty() {
            cat.text("Choose file…")
        } else {
            current
        };
        let area = self.captioned(&id, &file.label, theme::button_height(), 0);
        self.push(
            id,
            file.label,
            area,
            Kind::File {
                target: file.target,
                shown,
                enabled: file.enabled,
            },
        );
    }

    fn row(&mut self, row: ProfileRow, selected: bool, cat: Catalog) {
        self.close_flow();
        let height = theme::network_row_height();
        let id = match &row.identity {
            Some(profile) => format!("profile-row:{}", profile_key(profile)),
            // A profile this account may not read is listed but cannot be
            // chosen, so where it stands is all that names it.
            None => format!("profile-row:restricted.{}", self.items.len()),
        };
        let failed = row.unavailable.is_some();
        let detail = row
            .unavailable
            .unwrap_or_else(|| kind_label(cat, &row.kind));
        let (action, enabled, reason) = match row.select {
            Some(c) => (Some(Box::new(c.action)), c.enabled, c.reason),
            None => (None, false, None),
        };
        let area = Rect::new(self.left, self.y, self.width, height);
        self.push(
            id,
            row.label,
            area,
            Kind::Row {
                action,
                enabled,
                reason,
                selected,
                detail,
                failed,
            },
        );
        self.y += height + 2;
    }
}

fn profile_key(profile: &c::ProfileIdentity) -> String {
    format!("{}|{}|{}", profile.owner, profile.path, profile.uuid)
}

fn active_key(active: &c::ActiveIdentity) -> String {
    format!("{}|{}|{}", active.owner, active.path, active.uuid)
}

/// A reversible spelling, with disjoint tokens even for unexpected raw paths
/// containing a literal tilde. Keep the decimal suffix exactly as received.
fn compact_control_id(raw: &str) -> Option<String> {
    let id = raw
        .replace('~', "~~")
        .replace("/org/freedesktop/NetworkManager/Settings/", "~s")
        .replace("/org/freedesktop/NetworkManager/ActiveConnection/", "~a")
        .replace("/org/freedesktop/NetworkManager/Devices/", "~d");
    seeddesk_ui::inventory_identity::validate(&id, &mut BTreeSet::new()).ok()?;
    Some(id)
}

/// Overflow IDs come only from mutable sync admission and never collide with ordinary prefixes;
/// missing or exhausted admission stays None.
fn published_control_id(panel: Option<&Panel>, raw: &str) -> Option<String> {
    compact_control_id(raw).or_else(|| {
        panel?
            .overflow
            .get(raw)
            .map(|id| format!("network-overflow:{id}"))
    })
}

fn field_key(id: &FieldId) -> String {
    use c::IpField as I;
    match id {
        FieldId::Name => "name".into(),
        FieldId::Autoconnect => "autoconnect".into(),
        FieldId::Ip(fam, f) => format!(
            "{}.{}",
            fam.section(),
            match f {
                I::Method => "method",
                I::Addresses => "addresses",
                I::Gateway => "gateway",
                I::Dns => "dns",
                I::SearchDomains => "dns-search",
                I::IgnoreAutoDns => "ignore-auto-dns",
                I::Routes => "routes",
                I::NeverDefault => "never-default",
                I::RouteMetric => "route-metric",
            }
        ),
        FieldId::Address(fam, n) => format!("{}.address.{n}", fam.section()),
        FieldId::Route(fam, n, part) => format!(
            "{}.route.{n}.{}",
            fam.section(),
            match part {
                c::RouteField::Destination => "destination",
                c::RouteField::NextHop => "next-hop",
                c::RouteField::Metric => "metric",
            }
        ),
    }
}

/// The identity of a field's widget: what it edits, never a revision.
fn target_id(target: &InputTarget) -> String {
    match target {
        InputTarget::Profile(p, _, f) => {
            format!("profile:{}:field.{}", profile_key(p), field_key(&f.id))
        }
        InputTarget::Basic(u, f) => format!(
            "draft:{u}:{}",
            match f {
                BasicField::Name => "name",
                BasicField::Interface => "interface",
                BasicField::Ssid => "ssid",
                BasicField::Hidden => "hidden",
                BasicField::Security => "security",
                BasicField::Secret => "secret",
            }
        ),
        InputTarget::WireGuard(u, _, f) => {
            use WireGuardField as W;
            let part = match f {
                W::Name => "name".into(),
                W::Interface => "interface".into(),
                W::PrivateKey => "private-key".into(),
                W::Addresses => "addresses".into(),
                W::Dns => "dns".into(),
                W::ListenPort => "listen-port".into(),
                W::Mtu => "mtu".into(),
                W::PublicKey(n) => format!("peer.{n}.public-key"),
                W::PresharedKey(n) => format!("peer.{n}.preshared-key"),
                W::Endpoint(n) => format!("peer.{n}.endpoint"),
                W::AllowedIps(n) => format!("peer.{n}.allowed-ips"),
                W::Keepalive(n) => format!("peer.{n}.keepalive"),
            };
            format!("draft:{u}:{part}")
        }
        InputTarget::Hotspot(u, f) => format!(
            "draft:{u}:{}",
            match f {
                HotspotField::Name => "name",
                HotspotField::Ssid => "ssid",
                HotspotField::Passphrase => "passphrase",
            }
        ),
        InputTarget::Proxy(f) => format!(
            "proxy:{}",
            match f {
                ProxyField::Http => "http",
                ProxyField::Https => "https",
                ProxyField::Bypass => "bypass",
            }
        ),
        InputTarget::ProxyMode => "proxy:mode".into(),
    }
}

fn choice_key(target: &InputTarget, index: usize) -> String {
    let method = match target {
        InputTarget::Profile(_, _, f) => match &f.value {
            FieldValue::Method { choices, .. } => choices.get(index),
            _ => None,
        },
        _ => None,
    };
    match method {
        Some(c::Method::Auto) => "auto".into(),
        Some(c::Method::Manual) => "manual".into(),
        Some(c::Method::Disabled) => "disabled".into(),
        Some(c::Method::Unsupported(_)) => "unsupported".into(),
        None => index.to_string(),
    }
}

/// The identity of a control: what its action is about and does, never a
/// revision or its place on the sheet.
fn action_id(action: &Action) -> String {
    match action {
        Action::Select(p) => format!("profile-row:{}", profile_key(p)),
        Action::Edit(p, _, edit) => format!(
            "profile:{}:{}",
            profile_key(p),
            match edit {
                c::Edit::AddAddress(f) => format!("{}.add-address", f.section()),
                c::Edit::RemoveAddress(f, n) => format!("{}.remove-address.{n}", f.section()),
                c::Edit::AddRoute(f) => format!("{}.add-route", f.section()),
                c::Edit::RemoveRoute(f, n) => format!("{}.remove-route.{n}", f.section()),
                _ => "edit".into(),
            }
        ),
        Action::Field(p, _, id, _) => format!("profile:{}:field.{}", profile_key(p), field_key(id)),
        Action::Reload { profile, discard } => {
            format!(
                "profile:{}:{}",
                profile_key(profile),
                if *discard { "reload-discard" } else { "reload" }
            )
        }
        Action::Save(p) => format!("profile:{}:save", profile_key(p)),
        Action::Delete { profile, .. } => format!("profile:{}:delete", profile_key(profile)),
        Action::Reconnect { profile, .. } | Action::StartTunnel(profile) => {
            format!("profile:{}:reconnect", profile_key(profile))
        }
        Action::Stop(a) => format!("active:{}:disconnect", active_key(a)),
        Action::StartHotspot {
            profile,
            device,
            disruption_confirmed,
        } => format!(
            "profile:{}:start-hotspot:{device}{}",
            profile_key(profile),
            if *disruption_confirmed {
                ":confirmed"
            } else {
                ""
            }
        ),
        Action::Open(NewKind::Ethernet) => "new:ethernet".into(),
        Action::Open(NewKind::Wifi) => "new:wifi".into(),
        Action::Open(NewKind::WireGuard) => "new:wireguard".into(),
        Action::Open(NewKind::Hotspot { device }) => format!("new:hotspot:{device}"),
        Action::Basic(u, _) | Action::Hotspot(u, _) => format!("draft:{u}:edit"),
        Action::WireGuard(u, _, WireGuardEdit::AddPeer) => format!("draft:{u}:add-peer"),
        Action::WireGuard(u, _, WireGuardEdit::RemovePeer(n)) => {
            format!("draft:{u}:remove-peer.{n}")
        }
        Action::WireGuard(u, _, _) => format!("draft:{u}:edit"),
        Action::Submit(u) => format!("draft:{u}:save"),
        Action::Cancel(u) => format!("draft:{u}:cancel"),
        Action::LoadWireGuard { uuid, .. } => format!("draft:{uuid}:file"),
        Action::ProxyLoad | Action::ProxyReload => "proxy:reload".into(),
        Action::ProxyMode(_) => "proxy:mode".into(),
        Action::ProxyEdit(..) => "proxy:edit".into(),
        Action::ProxySave => "proxy:save".into(),
        Action::ProxyDiscard => "proxy:discard".into(),
        Action::SaveAll => "drafts:save-all".into(),
        Action::DiscardAll => "drafts:discard-all".into(),
        Action::KeepEditing => "drafts:keep-editing".into(),
        Action::Refresh => "profiles:refresh".into(),
    }
}

fn look(action: &Action) -> Look {
    match action {
        Action::Save(_)
        | Action::Submit(_)
        | Action::ProxySave
        | Action::StartHotspot {
            disruption_confirmed: true,
            ..
        } => Look::Primary,
        Action::Delete { .. } => Look::Danger,
        _ => Look::Plain,
    }
}

/// A control's words, with the device it is about where several devices
/// offer the same control.
fn control_label(app: &App, control: &Control) -> String {
    let device = match &control.action {
        Action::Open(NewKind::Hotspot { device }) | Action::StartHotspot { device, .. } => {
            Some(device.as_str())
        }
        _ => None,
    };
    match device.and_then(|path| app.devices().find(|d| d.path.as_str() == path)) {
        Some(device) => format!("{} · {}", control.label, device.interface),
        None => control.label.clone(),
    }
}

fn kind_label(cat: Catalog, kind: &str) -> String {
    match kind {
        "802-3-ethernet" => cat.text("Ethernet"),
        "802-11-wireless" => cat.text("Wi-Fi"),
        "wireguard" => "WireGuard".into(),
        "vpn" => "VPN".into(),
        other => other.to_owned(),
    }
}

fn sheet(app: &App) -> Laid {
    let (width, height) = app.size();
    let window = Rect::new(0, 0, width, height);
    let cat = app.configuration.catalog();
    let panel = app.configuration_ui.as_ref();
    let view = app.configuration.view();
    // Keep the selected operation's real outcome beside the controls even
    // when its detailed status above the editor has scrolled out of sight.
    let status = view
        .message
        .clone()
        .or_else(|| view.selected.as_ref().and_then(|p| p.feedback.clone()));
    let (header, rest) = window.split_top(theme::toolbar_height());
    let gutter = theme::role_scrollbar_width();
    let track_x = rest.right() - gutter - theme::role_gap();
    let left = rest.x + theme::margin();
    let column = (track_x - theme::margin() - left)
        .min(column_width())
        .max(0);
    let mut b = Builder {
        text: &app.text,
        cat,
        shown: panel.map(|panel| &panel.shown),
        left,
        width: column,
        y: theme::margin(),
        flow: None,
        items: Vec::new(),
    };
    let mut cancel = None;
    let View {
        confirmation,
        profiles,
        selected,
        active,
        drafts,
        proxy,
        controls,
        message,
    } = view;

    if let Some(conf) = confirmation {
        cancel = Some(b.confirmation(app, conf));
        b.space();
    }
    if let Some(message) = &message {
        b.failure("message", message);
    }

    let (new, general): (Vec<_>, Vec<_>) = controls
        .into_iter()
        .partition(|c| matches!(c.action, Action::Open(_)));
    for control in general {
        b.btn_for(app, control);
    }

    // Receipt links reuse the current inventory's actual Select control.
    let reviews: BTreeMap<_, _> = profiles
        .iter()
        .filter_map(|row| {
            let identity = row.identity.as_ref()?;
            let c = row.select.as_ref()?;
            Some((
                profile_key(identity),
                (
                    cat.text("Review saved profile"),
                    c.action.clone(),
                    c.enabled,
                    c.reason.clone(),
                ),
            ))
        })
        .collect();
    let review = |b: &mut Builder<'_>, prefix: &str, receipt: &c::ProfileIdentity| {
        if let Some((label, action, enabled, reason)) = reviews.get(&profile_key(receipt)) {
            b.control(
                prefix,
                label.clone(),
                Control {
                    label: label.clone(),
                    action: action.clone(),
                    enabled: *enabled,
                    reason: reason.clone(),
                },
            );
            b.close_flow();
        } else {
            b.muted(
                format!("{prefix}unavailable"),
                &cat.text("Saved. Refresh profiles to review it."),
            );
        }
    };

    let selected_id = selected.as_ref().map(|p| p.identity.clone());
    let selected_name = selected_id.as_ref().and_then(|id| {
        profiles
            .iter()
            .find(|r| r.identity.as_ref() == Some(id))
            .map(|r| r.label.clone())
    });
    b.section("profiles:heading", &cat.text("Saved profiles"));
    if profiles.is_empty() {
        b.muted("profiles:empty", &cat.text("No saved profiles."));
    }
    for row in profiles {
        let chosen = row.identity.is_some() && row.identity == selected_id;
        b.row(row, chosen, cat);
    }

    if let Some(profile) = selected {
        b.space();
        let title = match &selected_name {
            Some(name) => format!("{} · {name}", cat.text("Selected profile")),
            None => cat.text("Selected profile"),
        };
        cancel = editor(&mut b, app, profile, &title, cat).or(cancel);
    }

    b.section("active:heading", &cat.text("Active connections"));
    if active.is_empty() {
        b.muted("active:empty", &cat.text("No active connections."));
    }
    for (conn, control) in active {
        let mut line = conn.name.clone();
        let kind = kind_label(cat, &conn.kind);
        if !kind.is_empty() {
            line = format!("{line} · {kind}");
        }
        let state = match conn.state {
            1 => cat.text("Connecting…"),
            2 => cat.text("Connected"),
            3 => cat.text("Disconnecting…"),
            _ => String::new(),
        };
        if !state.is_empty() {
            line = format!("{line} · {state}");
        }
        b.plain(
            format!("active:{}:label", active_key(&conn.identity)),
            &line,
        );
        b.btn(control);
        b.close_flow();
    }

    b.section("new:heading", &cat.text("New profiles"));
    for control in new {
        b.btn_for(app, control);
    }
    for draft in drafts {
        let prefix = format!("draft:{}", draft.uuid);
        b.section(format!("{prefix}:heading"), &draft.title);
        if let Some(message) = &draft.message {
            b.plain(format!("{prefix}:message"), message);
        }
        if let Some(receipt) = &draft.receipt {
            review(&mut b, &format!("{prefix}:receipt:"), receipt);
        }
        if let Some(file) = draft.file {
            b.file(format!("{prefix}:file"), file, cat);
        }
        let (mut removes, mut rest_controls) = (Vec::new(), Vec::new());
        for c in draft.controls {
            match &c.action {
                Action::WireGuard(_, _, WireGuardEdit::RemovePeer(n)) => removes.push((*n, c)),
                _ => rest_controls.push(c),
            }
        }
        for field in draft.fields {
            let peer = match &field.target {
                InputTarget::WireGuard(_, _, WireGuardField::PublicKey(n)) => Some(*n),
                _ => None,
            };
            let trailing = peer.and_then(|n| {
                let at = removes.iter().position(|(m, _)| *m == n)?;
                let (_, c) = removes.remove(at);
                Some((c.label.clone(), c))
            });
            if let Some(n) = peer {
                b.muted(
                    format!("{prefix}:peer.{n}"),
                    &format!("{} {}", cat.text("Peer"), n + 1),
                );
            }
            b.input(field, trailing);
        }
        for c in rest_controls
            .into_iter()
            .chain(removes.into_iter().map(|(_, c)| c))
        {
            b.btn_for(app, c);
        }
        b.close_flow();
    }

    b.section("proxy:heading", &cat.text("Proxy for SeedDesk apps"));
    for (n, notice) in proxy.notices.iter().enumerate() {
        b.muted(format!("proxy:notice.{n}"), notice);
    }
    for field in proxy.fields {
        b.input(field, None);
    }
    for c in proxy.controls {
        b.btn(c);
    }
    if let Some(message) = &proxy.message {
        b.failure("proxy:message", message);
    }
    b.close_flow();

    // A disabled control explains itself before a previous successful operation's status. The
    // footer has room for whichever of them is longest: pointing at a control moves nothing.
    let footer_width = (width - theme::margin() * 2).max(1);
    let wrapped =
        |text: &str| words::wrap(&app.text, text, footer_width, theme::small_size()).len();
    let reasons: BTreeSet<&str> = b.items.iter().filter_map(Item::reason).collect();
    let reserved = reasons
        .into_iter()
        .chain(status.as_deref())
        .map(wrapped)
        .fold(FOOTER_LINES, usize::max);
    let footer_text = panel
        .and_then(|p| p.note.clone())
        .or_else(|| {
            let p = panel?;
            [p.hovered.as_ref(), p.focused.as_ref()]
                .into_iter()
                .flatten()
                .find_map(|id| {
                    b.items
                        .iter()
                        .find(|i| &i.id == id)?
                        .reason()
                        .map(str::to_owned)
                })
        })
        .or(status)
        .unwrap_or_default();
    let footer_lines = wrapped(&footer_text).max(reserved);
    let (body, footer) =
        rest.split_bottom(theme::line_height() * footer_lines as i32 + theme::role_gap() * 2);
    let track = Rect::new(
        track_x,
        body.y + theme::role_gap(),
        gutter,
        (body.height - theme::role_gap() * 2).max(0),
    );
    let extent = Extent::pixels(b.y + theme::margin(), body.height);
    let scroll = panel.map_or_else(ScrollView::new, |p| p.scroll);
    let offset = i32::try_from(scroll.within(extent)).unwrap_or(0);
    let mut items = b.items;
    for item in &mut items {
        item.area = item.area.offset(0, body.y - offset);
    }

    let back = cat.text("Back to connections");
    let back_w = ui::button_width(&app.text, &back);
    let close = Rect::new(
        header.right() - theme::margin() - back_w,
        header.y + (header.height - theme::button_height()) / 2,
        back_w,
        theme::button_height(),
    );
    let title = Rect::new(
        header.x + theme::margin(),
        header.y,
        (close.x - theme::role_gap() - header.x - theme::margin()).max(0),
        header.height,
    );
    let name = cat.text(TITLE);
    let mut standing = vec![
        Item {
            id: "configuration:title".into(),
            label: name.clone(),
            area: title,
            scrolled: false,
            kind: Kind::Words(Tone::Heading, vec![name]),
        },
        Item {
            id: "configuration:close".into(),
            label: back,
            area: close,
            scrolled: false,
            kind: Kind::Close,
        },
    ];
    standing.append(&mut items);

    Laid {
        window,
        header,
        body,
        footer,
        footer_text,
        items: standing,
        extent,
        bar: scroll.bar(track, extent),
        offset,
        cancel,
    }
}

/// The selected profile. Answers the control that withdraws a question asked in it.
fn editor(
    b: &mut Builder<'_>,
    app: &App,
    profile: ProfileView,
    title: &str,
    cat: Catalog,
) -> Option<String> {
    let key = profile_key(&profile.identity);
    b.words(format!("profile:{key}:heading"), title, Tone::Heading);
    for (n, status) in profile.statuses.iter().enumerate() {
        b.plain(format!("profile:{key}:status.{n}"), status);
    }
    if profile.dirty {
        b.muted(
            format!("profile:{key}:dirty"),
            &cat.text("Unsaved changes."),
        );
    }
    // Which control belongs beside which row, keyed by (route, family, row).
    let (mut adds, mut removes, mut rest) = (Vec::new(), Vec::new(), Vec::new());
    for control in profile.controls {
        match &control.action {
            Action::Edit(_, _, c::Edit::AddAddress(f)) => adds.push((false, *f, control)),
            Action::Edit(_, _, c::Edit::AddRoute(f)) => adds.push((true, *f, control)),
            Action::Edit(_, _, c::Edit::RemoveAddress(f, n)) => {
                removes.push((false, *f, *n, control))
            }
            Action::Edit(_, _, c::Edit::RemoveRoute(f, n)) => removes.push((true, *f, *n, control)),
            _ => rest.push(control),
        }
    }
    let mut common = Vec::new();
    let mut families: [(Vec<Input>, Vec<Input>, Vec<Input>); 2] = Default::default();
    for field in profile.fields {
        match &field.target {
            InputTarget::Profile(_, _, f) => match f.id {
                FieldId::Ip(fam, _) => families[usize::from(fam == c::Family::V6)].0.push(field),
                FieldId::Address(fam, _) => {
                    families[usize::from(fam == c::Family::V6)].1.push(field)
                }
                FieldId::Route(fam, _, _) => {
                    families[usize::from(fam == c::Family::V6)].2.push(field)
                }
                FieldId::Name | FieldId::Autoconnect => common.push(field),
            },
            _ => common.push(field),
        }
    }
    for field in common {
        b.input(field, None);
    }
    let mut take_remove = |route: bool, fam: c::Family, n: usize| {
        let at = removes
            .iter()
            .position(|(r, f, m, _)| *r == route && *f == fam && *m == n)?;
        let (_, _, _, c) = removes.remove(at);
        Some((c.label.clone(), c))
    };
    for (index, fam) in [c::Family::V4, c::Family::V6].into_iter().enumerate() {
        let (plain, addresses, routes) = std::mem::take(&mut families[index]);
        b.section(
            format!("profile:{key}:{}.heading", fam.section()),
            if fam == c::Family::V4 { "IPv4" } else { "IPv6" },
        );
        for field in plain {
            b.input(field, None);
        }
        for field in addresses {
            let row = match &field.target {
                InputTarget::Profile(_, _, f) => match f.id {
                    FieldId::Address(_, n) => Some(n),
                    _ => None,
                },
                _ => None,
            };
            b.input(field, row.and_then(|n| take_remove(false, fam, n)));
        }
        for field in routes {
            let row = match &field.target {
                InputTarget::Profile(_, _, f) => match f.id {
                    FieldId::Route(_, n, c::RouteField::Destination) => Some(n),
                    _ => None,
                },
                _ => None,
            };
            b.input(field, row.and_then(|n| take_remove(true, fam, n)));
        }
        for route in [false, true] {
            if let Some(at) = adds.iter().position(|(r, f, _)| *r == route && *f == fam) {
                b.btn(adds.remove(at).2);
            }
        }
        b.close_flow();
    }
    b.space();
    let leftover = adds
        .into_iter()
        .map(|(_, _, c)| c)
        .chain(removes.into_iter().map(|(_, _, _, c)| c));
    for c in rest.into_iter().chain(leftover) {
        b.btn_for(app, c);
    }
    b.close_flow();
    profile.confirmation.map(|question| {
        let cancel = b.confirmation(app, question);
        b.close_flow();
        cancel
    })
}

fn state_of(panel: &Panel, item: &Item) -> ButtonState {
    if !item.enabled() {
        ButtonState::Disabled
    } else if panel.hovered.as_deref() == Some(item.id.as_str()) {
        if panel.pressed.as_ref().map(|p| p.id.as_str()) == Some(item.id.as_str()) {
            ButtonState::Pressed
        } else {
            ButtonState::Hovered
        }
    } else {
        ButtonState::Idle
    }
}

fn paint_item(canvas: &mut Canvas, text: &Text, panel: &Panel, item: &Item) {
    let state = state_of(panel, item);
    let focused = panel.focused.as_deref() == Some(item.id.as_str());
    let mut d = ui::Draw(canvas, text);
    match &item.kind {
        Kind::Words(tone, lines) => {
            let (size, colour) = match tone {
                Tone::Heading => (theme::title_size(), theme::role_text_strong()),
                Tone::Plain => (theme::text_size(), theme::role_text()),
                Tone::Muted => (theme::text_size(), theme::role_text_muted()),
                Tone::Failure => (theme::text_size(), theme::role_failed()),
            };
            let line = item.area.height / i32::try_from(lines.len().max(1)).unwrap_or(1);
            d.lines(item.area, line, lines, size, colour);
        }
        Kind::Close => d.button(item.area, &item.label, Look::Plain, focused, state),
        Kind::Button { look, .. } => d.button(item.area, &item.label, *look, focused, state),
        Kind::File { shown: face, .. } | Kind::Reveal { face, .. } => {
            d.button(item.area, face, Look::Plain, focused, state);
        }
        Kind::Choice { chosen, .. } => {
            let style = ButtonStyle {
                label_size: theme::text_size(),
                ..ButtonStyle::choice(*chosen)
            }
            .focused(focused);
            controls::button(d.0, d.1, item.area, &item.label, &style, state);
        }
        Kind::Toggle { on, .. } => controls::styled_check_box(
            d.0,
            d.1,
            item.area,
            &item.label,
            *on,
            state,
            &CheckBoxStyle::standard().focused(focused),
        ),
        Kind::Row {
            selected,
            detail,
            failed,
            ..
        } => {
            let _control = seeddesk_app_drawing::shown_text::control();
            let face = if *selected {
                theme::row_selected()
            } else if matches!(state, ButtonState::Hovered | ButtonState::Pressed) {
                theme::role_row_hovered()
            } else {
                theme::role_panel()
            };
            d.0.fill_rounded(item.area, theme::role_radius(), face);
            if focused {
                d.0.stroke(item.area, 1, theme::row_focused());
            }
            let inner = item.area.inset_xy(theme::margin(), 0);
            let (name, about) = inner.split_right(inner.width * 2 / 5);
            let name_colour = if state == ButtonState::Disabled {
                theme::role_text_muted()
            } else {
                theme::role_text_strong()
            };
            let about_colour = if *failed {
                theme::role_failed()
            } else {
                theme::role_text_muted()
            };
            d.text(name, &item.label, theme::text_size(), name_colour);
            d.aligned(
                about,
                Align::Right,
                detail,
                theme::small_size(),
                about_colour,
            );
        }
        Kind::Entry { read_only, .. } => {
            let empty = Field::default();
            let field = panel.fields.get(&item.id).unwrap_or(&empty);
            let content = item.area.inset_xy(7, 0);
            if read_only.is_some() {
                controls::disabled_field_box(d.0, d.1, item.area, content, field, "");
            } else {
                controls::styled_field_box(
                    d.0,
                    d.1,
                    item.area,
                    content,
                    field,
                    focused,
                    "",
                    &theme::field(),
                );
            }
        }
    }
}

/// What one probe of the sheet reports: the sheet, and the one thing at the
/// point. Field contents never appear here; the inventory states a plain
/// field's text, and never a secret's.
pub fn inspect(app: &App, nodes: &mut Hierarchy, x: f64, y: f64) {
    let laid = sheet(app);
    nodes.push_rect(
        app.configuration.catalog().text(TITLE),
        "group",
        false,
        laid.window,
        &[SOURCE, DRAW],
    );
    if laid.footer.holds(x, y) {
        if !laid.footer_text.is_empty() {
            nodes.push_rect(
                laid.footer_text.as_str(),
                "label",
                false,
                laid.footer,
                &[SOURCE, DRAW],
            );
        }
        return;
    }
    let Some(item) = laid.items.iter().find(|i| laid.visible(i).holds(x, y)) else {
        return;
    };
    let sources: &[WidgetSource] = if item.interactive() {
        &[SOURCE, DRAW, ACTION]
    } else {
        &[SOURCE, DRAW]
    };
    nodes.push_rect(
        item.label.as_str(),
        item.role(),
        item.interactive() && item.enabled(),
        laid.visible(item),
        sources,
    );
}

fn facts(panel: Option<&Panel>, item: &Item) -> (Option<WidgetValue>, WidgetInteractionState) {
    let interactive = item.interactive();
    let enabled = interactive && item.enabled();
    let focused = panel.and_then(|p| p.focused.as_deref()) == Some(item.id.as_str());
    let mut state = WidgetInteractionState {
        interactive,
        enabled,
        supports_press: enabled,
        focused: interactive.then_some(focused),
        checked: None,
        selected: None,
        expanded: None,
    };
    match &item.kind {
        Kind::Toggle { on, .. } => state.checked = Some(*on),
        Kind::Choice { chosen, .. } => {
            state.checked = Some(*chosen);
            state.selected = Some(*chosen);
        }
        Kind::Row { selected, .. } => state.selected = Some(*selected),
        _ => {}
    }
    let value = match &item.kind {
        Kind::Entry { .. } => panel
            .and_then(|p| p.fields.get(&item.id))
            .and_then(Field::inventory_value),
        Kind::Words(..) if item.id == "configuration:status" => {
            Some(WidgetValue::text(&item.label, None))
        }
        _ => None,
    };
    (value, state)
}

/// Every node of the sheet that can be seen, each reached through the same
/// probe **Point at...** answers, with its stable identity, its exact
/// interaction facts and a plain field's text.
pub fn inventory(app: &App, max_nodes: u32) -> WidgetInventoryPayload {
    let laid = sheet(app);
    let panel = app.configuration_ui.as_ref();
    let centre = |a: Rect| (f64::from(a.centre_x()), f64::from(a.centre_y()));
    let footer_item = Item {
        id: "configuration:status".into(),
        label: laid.footer_text.clone(),
        area: laid.footer,
        scrolled: false,
        kind: Kind::Words(Tone::Plain, vec![laid.footer_text.clone()]),
    };
    let (wx, wy) = centre(laid.window);
    let mut probes = vec![(wx, wy, None)];
    if !laid.footer_text.is_empty() {
        let (fx, fy) = centre(laid.footer);
        probes.push((fx, fy, Some(&footer_item)));
    }
    for item in &laid.items {
        let area = laid.visible(item);
        if !area.is_empty() {
            let (ix, iy) = centre(area);
            probes.push((ix, iy, Some(item)));
        }
    }
    ui::collect_inventory(
        probes,
        max_nodes,
        |x, y| page_inspect::payload(app, x, y),
        |depth, last, node, _, item| {
            let mine = item.filter(|item| {
                depth == last
                    && node.label == super::widget::label_of(&item.label)
                    && node.role == item.role()
            });
            match mine {
                Some(item) => {
                    let (value, interaction) = facts(panel, item);
                    let control_id = published_control_id(panel, &item.id);
                    // Text facets require a stable semantic ID. Allocation
                    // exhaustion must not invalidate the rest of the provider.
                    let value = control_id.as_ref().and(value);
                    (control_id, value, interaction)
                }
                None => (None, None, WidgetInteractionState::default()),
            }
        },
    )
}

impl App {
    #[must_use]
    pub fn configuration_open(&self) -> bool {
        self.configuration_ui.is_some()
    }

    pub fn open_configuration(&mut self) {
        self.configuration_ui.get_or_insert_with(Panel::default);
        self.buttons.cancel();
        self.configuration_sync();
        self.dirty = true;
    }

    /// Open the sheet where `part` of it stands: a heading's or a control's
    /// identity, or the beginning of one.
    pub(super) fn open_configuration_at(&mut self, part: &'static str) {
        if self.configuration_ui.is_none() {
            self.open_configuration();
        }
        self.configuration_show(part);
        let read = self.configuration_read();
        if let Some(panel) = self.configuration_ui.as_mut() {
            panel.looked_for = (!read).then_some(part);
        }
    }

    /// Whether the saved profiles were read, or could not be.
    fn configuration_read(&self) -> bool {
        let profiles = &self.configuration.profiles;
        profiles.inventory.is_some() || profiles.inventory_error.is_some()
    }

    /// Bring one part of the sheet into view and give the keyboard to the
    /// first control there that can be used.
    fn configuration_show(&mut self, part: &str) {
        let laid = sheet(self);
        let Some(panel) = self.configuration_ui.as_mut() else {
            return;
        };
        let Some(found) = laid
            .items
            .iter()
            .position(|item| item.scrolled && item.id.starts_with(part))
        else {
            return;
        };
        let item = &laid.items[found];
        let usable = |item: &Item| item.interactive() && item.enabled();
        let control = if usable(item) {
            Some(item)
        } else {
            laid.items[found + 1..]
                .iter()
                .take_while(|item| !matches!(item.kind, Kind::Words(Tone::Heading, _)))
                .find(|item| usable(item))
        };
        panel.focused = control.map(|control| control.id.clone());
        if let Some(control) = control {
            laid.reveal(&mut panel.scroll, control);
        }
        laid.reveal(&mut panel.scroll, item);
        self.dirty = true;
    }

    /// The person took over: what a search asked for stays where it is.
    fn configuration_taken_up(&mut self) {
        if let Some(panel) = self.configuration_ui.as_mut() {
            panel.looked_for = None;
        }
    }

    /// Take the sheet away. Drafts, the profile being edited and the proxy
    /// draft stay where the business half keeps them.
    pub fn close_configuration(&mut self) {
        if self.configuration_asking() {
            return;
        }
        self.configuration_ui = None;
        self.configuration.delete_confirmation = None;
        self.dirty = true;
    }

    /// The page stopped being shown: what was typed stays, but no secret stays readable and no
    /// question waits for a press nobody can see the reason of.
    pub(super) fn configuration_hidden(&mut self) {
        self.configuration.delete_confirmation = None;
        if let Some(panel) = self.configuration_ui.as_mut() {
            for id in std::mem::take(&mut panel.shown) {
                if let Some(field) = panel.fields.get_mut(&id) {
                    field.set_secret(true);
                }
            }
        }
        self.configuration_sync();
        self.dirty = true;
    }

    /// The question standing on the sheet, by its identity.
    pub(super) fn configuration_question(&self) -> Option<(c::ProfileIdentity, bool)> {
        let model = &self.configuration;
        let deleting = model.delete_confirmation.clone().map(|p| (p, true));
        deleting.or_else(|| {
            let (profile, _) = model.start_confirmation.clone()?;
            Some((profile, false))
        })
    }

    /// Put the keys on the safe answer of a question just asked and bring both into view; once it
    /// is withdrawn, put them back on the control that asked it.
    pub(super) fn configuration_asked(&mut self, before: Option<(c::ProfileIdentity, bool)>) {
        let question = self.configuration_question();
        if question == before {
            return;
        }
        let laid = sheet(self);
        let Some(panel) = self.configuration_ui.as_mut() else {
            return;
        };
        let target = match (&question, &before) {
            (Some(_), _) => laid.cancel.clone(),
            (None, Some((profile, true))) => {
                Some(format!("profile:{}:delete", profile_key(profile)))
            }
            (None, _) => None,
        };
        let Some(item) = target
            .and_then(|id| laid.find(&id))
            .filter(|item| item.enabled())
        else {
            return;
        };
        panel.focused = Some(item.id.clone());
        laid.reveal(&mut panel.scroll, item);
        if let Some(words) = question.and_then(|_| laid.find(CONFIRMATION)) {
            laid.reveal(&mut panel.scroll, words);
        }
    }

    /// Whether File Explorer is asking which file for the sheet.
    #[must_use]
    pub fn configuration_asking(&self) -> bool {
        self.configuration_ui
            .as_ref()
            .is_some_and(|p| p.asked.is_some())
    }

    /// Take File Explorer's answer once it came, and bring the fields up to
    /// what the view now says.
    pub fn configuration_tick(&mut self) {
        let answer = self
            .configuration_ui
            .as_mut()
            .and_then(|p| p.asked.as_mut())
            .and_then(|(asked, _)| asked.poll());
        if let Some(answer) = answer {
            let target = self
                .configuration_ui
                .as_mut()
                .and_then(|p| p.asked.take())
                .map(|(_, target)| target);
            self.configuration_chosen(target, answer);
        }
        self.configuration_sync();
        if self.configuration_read() {
            let part = self
                .configuration_ui
                .as_mut()
                .and_then(|panel| panel.looked_for.take());
            if let Some(part) = part {
                self.configuration_show(part);
            }
        }
    }

    /// Reconcile every field with the authoritative value. Equal accepted text
    /// preserves the shared field's caret, selection and undo history; changed
    /// or cleared values also replace a focused field immediately.
    pub fn configuration_sync(&mut self) {
        if self.configuration_ui.is_none() {
            return;
        }
        let laid = sheet(self);
        let Some(panel) = self.configuration_ui.as_mut() else {
            return;
        };
        let mut present = BTreeSet::new();
        let mut changed = false;
        for item in &laid.items {
            if compact_control_id(&item.id).is_none() {
                let _ = panel.overflow.intern(&item.id);
            }
            let Kind::Entry { secret, text, .. } = &item.kind else {
                continue;
            };
            present.insert(item.id.clone());
            match panel.fields.get_mut(&item.id) {
                Some(field) => {
                    if field.set_if_changed(text) {
                        changed = true;
                        // Another value than the one the person chose to look at.
                        if panel.shown.remove(&item.id) {
                            field.set_secret(true);
                        }
                    }
                }
                None => {
                    let mut field = if *secret {
                        Field::secret()
                    } else {
                        Field::default()
                    };
                    field.set(text.as_str());
                    panel.fields.insert(item.id.clone(), field);
                    changed = true;
                }
            }
        }
        panel.fields.retain(|id, _| present.contains(id));
        panel.shown.retain(|id| present.contains(id));
        if panel
            .focused
            .as_ref()
            .is_some_and(|id| laid.find(id).is_none_or(|item| !item.enabled()))
        {
            panel.focused = None;
            changed = true;
        }
        self.dirty |= changed;
    }

    fn configuration_chosen(&mut self, target: Option<FileTarget>, answer: Answer) {
        self.dirty = true;
        match answer {
            Answer::Files { files, .. } => {
                if let (Some(target), Some(path)) = (target, files.into_iter().next()) {
                    self.configuration_action(target.select(path));
                }
            }
            Answer::Unavailable(reason) => {
                if let Some(panel) = self.configuration_ui.as_mut() {
                    panel.note = Some(reason);
                }
            }
            Answer::Item { .. } | Answer::Cancelled => {}
        }
    }

    fn configuration_input(&mut self, target: &InputTarget, value: InputValue) {
        match target.action(value) {
            Ok(action) => self.configuration_action(action),
            Err(failure) => {
                let words = self.configuration.catalog().failure(&failure);
                if let Some(panel) = self.configuration_ui.as_mut() {
                    panel.note = Some(words);
                }
                self.dirty = true;
            }
        }
    }

    fn configuration_activate(&mut self, id: &str) {
        if let Some(item) = sheet(self).items.into_iter().find(|item| item.id == id) {
            self.configuration_activate_item(item);
        }
    }

    /// Use the action this control offered when it was admitted.
    fn configuration_activate_item(&mut self, item: Item) {
        if !item.enabled() {
            return;
        }
        if let Some(panel) = self.configuration_ui.as_mut() {
            panel.note = None;
        }
        match item.kind {
            Kind::Close => self.close_configuration(),
            Kind::Button { action, .. }
            | Kind::Row {
                action: Some(action),
                ..
            } => {
                self.configuration_action(*action);
            }
            Kind::Toggle { target, on, .. } => {
                self.configuration_input(&target, InputValue::Toggle(!on));
            }
            Kind::Choice { target, index, .. } => {
                self.configuration_input(&target, InputValue::Choice(index));
            }
            Kind::File { target, .. } => self.configuration_ask_file(target, item.label),
            Kind::Reveal { entry, .. } => {
                if let Some(panel) = self.configuration_ui.as_mut() {
                    let show = !panel.shown.remove(&entry);
                    if let Some(field) = panel.fields.get_mut(&entry) {
                        field.set_secret(!show);
                        if show {
                            panel.shown.insert(entry);
                        }
                    }
                }
            }
            Kind::Entry { .. } => {
                if let Some(panel) = self.configuration_ui.as_mut() {
                    panel.focused = Some(item.id);
                }
            }
            Kind::Row { action: None, .. } | Kind::Words(..) => {}
        }
        self.dirty = true;
    }

    fn configuration_ask_file(&mut self, target: FileTarget, heading: String) {
        let verb = self.configuration.catalog().text("Use this file");
        let Some(panel) = self.configuration_ui.as_mut().filter(|p| p.asked.is_none()) else {
            return;
        };
        panel.asked = Some((ui::ask_open_file(heading, verb), target));
        self.dirty = true;
    }

    /// What was typed into the focused field, handed to its target as the
    /// view states it now. A refused edit puts the field back and says why.
    pub fn configuration_field_changed(&mut self) {
        let Some(id) = self
            .configuration_ui
            .as_ref()
            .and_then(|p| p.focused.clone())
        else {
            return;
        };
        let Some(Item {
            kind:
                Kind::Entry {
                    target,
                    secret,
                    text,
                    ..
                },
            ..
        }) = sheet(self).items.into_iter().find(|i| i.id == id)
        else {
            return;
        };
        let Some(typed) = self
            .configuration_ui
            .as_ref()
            .and_then(|p| p.fields.get(&id))
            .map(|f| f.text().to_owned())
        else {
            return;
        };
        let value = if secret {
            InputValue::Secret(Secret(typed))
        } else {
            InputValue::Text(typed)
        };
        match target.action(value) {
            Ok(action) => self.configuration_action(action),
            Err(failure) => {
                let words = self.configuration.catalog().failure(&failure);
                if let Some(panel) = self.configuration_ui.as_mut() {
                    if let Some(field) = panel.fields.get_mut(&id) {
                        field.set(text.as_str());
                    }
                    panel.note = Some(words);
                }
                self.dirty = true;
            }
        }
        // Re-layout and reveal after input (dirty marker/footer may shift geometry); passive sync
        // must preserve scroll.
        let laid = sheet(self);
        if let Some(panel) = self.configuration_ui.as_mut() {
            if let Some(item) = laid
                .find(&id)
                .filter(|item| item.editable_entry() && panel.focused.as_ref() == Some(&id))
            {
                self.dirty |= laid.reveal(&mut panel.scroll, item);
            }
        }
    }

    pub fn configuration_text_field(&self) -> Option<field_input::View<'_>> {
        let panel = self
            .configuration_ui
            .as_ref()
            .filter(|p| p.asked.is_none())?;
        let id = panel.focused.as_ref()?;
        let item = sheet(self).find(id).filter(|i| i.editable_entry())?.area;
        Some(theme::field().view(&self.text, panel.fields.get(id)?, item.inset_xy(7, 0)))
    }

    pub fn configuration_text_field_mut(&mut self) -> Option<&mut Field> {
        let laid = sheet(self);
        let panel = self
            .configuration_ui
            .as_mut()
            .filter(|p| p.asked.is_none())?;
        let id = panel.focused.clone()?;
        laid.find(&id).filter(|i| i.editable_entry())?;
        panel.fields.get_mut(&id)
    }

    pub fn configuration_focus_field_at(&mut self, x: f64, y: f64) -> bool {
        let laid = sheet(self);
        let Some(panel) = self.configuration_ui.as_mut().filter(|p| p.asked.is_none()) else {
            return false;
        };
        let Some(item) = laid.at(x, y).filter(|i| i.editable_entry()) else {
            return false;
        };
        panel.focused = Some(item.id.clone());
        panel.note = None;
        self.dirty = true;
        true
    }

    #[must_use]
    pub fn configuration_pointer_state(&self) -> Option<ButtonState> {
        let panel = self
            .configuration_ui
            .as_ref()
            .filter(|p| p.asked.is_none())?;
        let (x, y) = panel.pointer?;
        let laid = sheet(self);
        let item = laid
            .at(x, y)
            .filter(|i| !matches!(i.kind, Kind::Entry { .. }))?;
        Some(state_of(panel, item))
    }

    pub fn configuration_pointer_moved(&mut self, x: f64, y: f64) {
        let laid = sheet(self);
        let Some(panel) = self.configuration_ui.as_mut() else {
            return;
        };
        panel.pointer = Some((x, y));
        if panel.scroll.held() {
            self.dirty |= panel.scroll.drag(laid.bar, x, y, laid.extent);
            return;
        }
        let hovered = laid.at(x, y).map(|i| i.id.clone());
        if panel.hovered != hovered {
            panel.hovered = hovered;
            self.dirty = true;
        }
    }

    pub fn configuration_pointer_left(&mut self) {
        if let Some(panel) = self.configuration_ui.as_mut() {
            panel.pointer = None;
            panel.hovered = None;
            if !panel.scroll.held() {
                panel.pressed = None;
            }
            self.dirty = true;
        }
    }

    pub fn configuration_pressed(&mut self, x: f64, y: f64) {
        self.configuration_taken_up();
        let laid = sheet(self);
        let Some(panel) = self.configuration_ui.as_mut().filter(|p| p.asked.is_none()) else {
            return;
        };
        panel.pointer = Some((x, y));
        self.dirty = true;
        if laid.bar.is_shown() && laid.bar.track.holds(x, y) {
            panel.scroll.press(laid.bar, x, y, laid.extent);
            return;
        }
        let item = laid.at(x, y);
        panel.hovered = item.map(|i| i.id.clone());
        let pressed = item.filter(|i| i.enabled()).map(|i| i.id.clone());
        if let Some(id) = &pressed {
            panel.focused = Some(id.clone());
        }
        panel.pressed = laid
            .items
            .into_iter()
            .find(|i| Some(&i.id) == pressed.as_ref());
    }

    pub fn configuration_released(&mut self, x: f64, y: f64) {
        let laid = sheet(self);
        let Some(panel) = self.configuration_ui.as_mut() else {
            return;
        };
        panel.pointer = Some((x, y));
        panel.scroll.release();
        let pressed = panel.pressed.take();
        self.dirty = true;
        let under = laid.at(x, y).filter(|i| i.enabled());
        // Geometry and availability must still agree, but the action keeps
        // its original revision so a shifted row cannot steal the release.
        if let Some(item) = pressed.filter(|i| under.is_some_and(|u| u.id == i.id)) {
            self.configuration_activate_item(item);
        }
    }

    pub fn configuration_wheel(&mut self, wheel: Wheel) {
        self.configuration_taken_up();
        let laid = sheet(self);
        let Some(panel) = self.configuration_ui.as_mut() else {
            return;
        };
        let notch = usize::try_from(theme::WHEEL_ROWS * theme::line_height()).unwrap_or(0);
        self.dirty |=
            panel.scroll.clamp(laid.extent) | panel.scroll.wheel(wheel, notch, 1.0, laid.extent);
    }

    pub fn configuration_key(
        &mut self,
        key: Key,
        modifiers: TextFieldModifiers,
        typed: Option<&str>,
    ) -> bool {
        if self.configuration_asking() {
            return true;
        }
        self.configuration_taken_up();
        let laid = sheet(self);
        let focused = self
            .configuration_ui
            .as_ref()
            .and_then(|p| p.focused.clone());
        let on_entry = focused
            .as_ref()
            .and_then(|id| laid.find(id))
            .is_some_and(|i| matches!(i.kind, Kind::Entry { .. }));
        match key {
            Key::Escape => {
                match laid.cancel.clone() {
                    Some(id) => self.configuration_activate(&id),
                    None => self.close_configuration(),
                }
                return true;
            }
            Key::Tab => {
                self.configuration_step(&laid, modifiers.shift);
                return true;
            }
            _ => {}
        }
        if on_entry {
            return false;
        }
        if let Some(id) =
            focused.filter(|_| matches!(key, Key::Enter | Key::Space) || typed == Some(" "))
        {
            self.configuration_activate(&id);
            return true;
        }
        let Some(panel) = self.configuration_ui.as_mut() else {
            return false;
        };
        let line = isize::try_from(theme::line_height()).unwrap_or(1);
        let overlap = usize::try_from(theme::line_height()).unwrap_or(0);
        let moved = match key {
            Key::Up => panel.scroll.scroll_by(-3 * line, laid.extent),
            Key::Down => panel.scroll.scroll_by(3 * line, laid.extent),
            Key::PageUp => panel.scroll.page_by(-1, overlap, laid.extent),
            Key::PageDown => panel.scroll.page_by(1, overlap, laid.extent),
            Key::Home => panel.scroll.set(0, laid.extent),
            Key::End => panel.scroll.set(laid.extent.furthest(), laid.extent),
            _ => return false,
        };
        self.dirty |= moved;
        true
    }

    fn configuration_step(&mut self, laid: &Laid, back: bool) {
        let order: Vec<&Item> = laid
            .items
            .iter()
            .filter(|i| i.interactive() && i.enabled())
            .collect();
        let Some(panel) = self.configuration_ui.as_mut() else {
            return;
        };
        let current = panel
            .focused
            .as_ref()
            .and_then(|id| order.iter().position(|i| &i.id == id));
        let Some(next) = ui::cycle_index(order.len(), current, back, |_| true) else {
            return;
        };
        let item = order[next];
        panel.focused = Some(item.id.clone());
        laid.reveal(&mut panel.scroll, item);
        self.dirty = true;
    }

    pub fn configuration_paint(&self, canvas: &mut Canvas) {
        let Some(panel) = self.configuration_ui.as_ref() else {
            return;
        };
        let laid = sheet(self);
        canvas.cover(laid.window);
        canvas.fill(laid.window, theme::role_background());
        canvas.clipped(laid.body, |canvas| {
            for item in laid
                .items
                .iter()
                .filter(|i| i.scrolled && !laid.visible(i).is_empty())
            {
                paint_item(canvas, &self.text, panel, item);
            }
        });
        canvas.cover(laid.header);
        canvas.fill(laid.header, theme::role_chrome());
        canvas.fill(
            Rect::new(
                laid.header.x,
                laid.header.bottom() - 1,
                laid.header.width,
                1,
            ),
            theme::role_divider(),
        );
        canvas.cover(laid.footer);
        canvas.fill(laid.footer, theme::role_chrome());
        canvas.fill(
            Rect::new(laid.footer.x, laid.footer.y, laid.footer.width, 1),
            theme::role_divider(),
        );
        for item in laid.items.iter().filter(|i| !i.scrolled) {
            paint_item(canvas, &self.text, panel, item);
        }
        let footer = laid.footer.inset_xy(theme::margin(), theme::role_gap());
        let lines = words::wrap(
            &self.text,
            &laid.footer_text,
            footer.width,
            theme::small_size(),
        );
        ui::Draw(canvas, &self.text).lines(
            footer,
            theme::line_height(),
            &lines,
            theme::small_size(),
            theme::role_text_muted(),
        );
        if laid.bar.is_shown() {
            laid.bar.paint(canvas, scrollbar::Look::standard());
        }
    }
}

#[cfg(test)]
#[path = "configuration_ui_tests.rs"]
mod tests;

#[cfg(any(test, feature = "test-support"))]
#[path = "configuration_ui_test_support.rs"]
pub mod test_support;

#[cfg(feature = "test-support")]
impl Panel {
    /// Observe a field without granting the window fixture renderer mutation.
    pub fn field(&self, id: &str) -> Option<&Field> {
        self.fields.get(id)
    }
}
