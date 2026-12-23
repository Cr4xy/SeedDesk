//! The **Displays** tab: which displays are on, how they stand beside each other, and each one's
//! resolution, refresh rate, scaling, orientation and menu bar.
//!
//! The desktop makes every choice in the staged arrangement and says what the displays offer then,
//! so what stands here is what Apply would hand over.

use super::wire::{Display, Edge, Edit, Operation, Orientation, Request, Side, Staged};
use super::{display_label, Desktop, APPLY, DISCARD, REFRESH};
use crate::localization::{message, text as t, Failure, Failures};
use seeddesk_app_services::regional;
use seeddesk_control_ui::{Action, DropdownOption, Model, Row, UnsavedForm, View};
use std::collections::BTreeMap;
use std::time::Duration;

/// What a press asks for.
#[derive(Clone)]
enum Press {
    /// Show another display's settings.
    Select(String),
    Edit(String, Edit),
}

/// The choices made and not applied, over the arrangement they started from.
struct Draft {
    staged: Staged,
    base: Vec<Display>,
}

pub struct Arrangement {
    desktop: Desktop,
    /// The display whose settings are shown; the primary one until another is chosen.
    selected: Option<String>,
    draft: Option<Draft>,
    failures: Failures,
}

#[derive(Default)]
struct Rows {
    rows: Vec<Row>,
    presses: BTreeMap<String, Press>,
}

impl Arrangement {
    #[must_use]
    pub fn new() -> Self {
        Self::with_relay(Box::new(super::relay))
    }

    pub(super) fn with_relay(relay: super::Relay) -> Self {
        Self {
            desktop: Desktop::new(relay),
            selected: None,
            draft: None,
            failures: Failures::default(),
        }
    }

    /// The displays as they would be after Apply.
    fn displays(&self) -> &[Display] {
        match (&self.draft, &self.desktop.snapshot) {
            (Some(draft), _) => &draft.staged.displays,
            (None, Some(snapshot)) => &snapshot.displays,
            (None, None) => &[],
        }
    }

    /// The displays were changed elsewhere since the first choice was made here.
    fn overtaken(&self) -> bool {
        let settled = |display: &Display| Display {
            adaptive_sync_refused: false,
            ..display.clone()
        };
        match (&self.draft, &self.desktop.snapshot) {
            (Some(draft), Some(snapshot)) => !draft
                .base
                .iter()
                .map(settled)
                .eq(snapshot.displays.iter().map(settled)),
            _ => false,
        }
    }

    fn shown(&self) -> Option<&Display> {
        let displays = self.displays();
        displays
            .iter()
            .find(|display| Some(&display.connector) == self.selected.as_ref())
            .or_else(|| displays.iter().find(|display| display.primary))
            .or_else(|| displays.first())
    }

    fn read(&mut self) {
        match self.desktop.read() {
            Ok(failed) => {
                self.failures.read(Ok(()));
                if let Some(failed) = failed {
                    self.failures.refuse(failed);
                }
            }
            Err(failure) => self.failures.read(Err(failure)),
        }
    }

    fn edit(&mut self, display: &str, edit: &Edit) -> Result<(), Failure> {
        let staged = self.desktop.stage(&Request::of(Operation::StageDisplays {
            draft: self.draft.as_ref().map(|draft| &draft.staged.draft),
            display,
            edit,
        }))?;
        let base = match self.draft.take() {
            Some(draft) => draft.base,
            None => self
                .desktop
                .snapshot
                .as_ref()
                .map(|snapshot| snapshot.displays.clone())
                .unwrap_or_default(),
        };
        // Back at what is in use: there is nothing to apply.
        self.draft = staged.changed.then_some(Draft { staged, base });
        Ok(())
    }

    fn apply(&mut self) -> Result<(), Failure> {
        let Some(draft) = &self.draft else {
            return Ok(());
        };
        self.desktop.change(&Request::of(Operation::ApplyDisplays {
            draft: &draft.staged.draft,
        }))?;
        self.draft = None;
        Ok(())
    }

    fn rows(&self) -> Rows {
        let mut rows = Rows::default();
        let displays = self.displays();
        let Some(shown) = self.shown() else {
            rows.text(
                "displays-about",
                t("Screens, resolution, scaling, refresh rate, night light and color profiles"),
            );
            return rows;
        };
        // While the desktop asks whether to keep a change, the displays are not what they seem.
        let usable = !self.desktop.settling();
        rows.arrangement(displays, usable);
        rows.display(displays, shown, usable);
        let obstacle = self
            .draft
            .as_ref()
            .and_then(|draft| draft.staged.obstacle.clone());
        let overtaken = self.overtaken();
        if overtaken {
            rows.warning(
                "displays-overtaken",
                t("The displays were changed elsewhere in the meantime. Discard your changes to start from what is in use now."),
            );
        } else if let Some(obstacle) = &obstacle {
            rows.warning("displays-obstacle", obstacle.clone());
        }
        super::apply_rows(
            &mut rows.rows,
            self.draft.is_some() && obstacle.is_none() && !overtaken && usable,
            self.draft.is_some(),
            self.desktop.settling(),
        );
        rows
    }
}

impl Rows {
    fn text(&mut self, id: &str, words: impl Into<String>) {
        self.rows.push(Row::text(id, words));
    }

    fn warning(&mut self, id: &str, words: impl Into<String>) {
        self.rows.push(Row::warning(id, words));
    }

    fn check(&mut self, id: &str, label: &'static str, on: bool, enabled: bool, press: Press) {
        self.rows.push(Row::check(id, t(label), on, enabled));
        self.presses.insert(id.into(), press);
    }

    /// A dropdown whose answers' ids name their values, so a press asks for what it showed.
    fn dropdown(
        &mut self,
        id: &str,
        label: &'static str,
        answers: Vec<(String, String, Press)>,
        chosen: Option<usize>,
        enabled: bool,
    ) {
        let options = answers
            .into_iter()
            .map(|(value, label, press)| {
                let answer = format!("{id}:{value}");
                self.presses.insert(answer.clone(), press);
                DropdownOption::new(answer, label)
            })
            .collect();
        self.rows
            .push(Row::dropdown(id, t(label), options, chosen, enabled));
    }

    fn arrangement(&mut self, displays: &[Display], usable: bool) {
        self.rows.push(Row::group_heading(
            "arrangement-group",
            t("Display arrangement"),
        ));
        let several = displays.len() > 1;
        let mirrored = displays.iter().any(|display| display.mirrored);
        let on = displays.iter().filter(|display| display.enabled).count();
        let primary = displays
            .iter()
            .find(|display| display.primary)
            .unwrap_or(&displays[0]);
        for (id, label, mirror) in [
            ("extend", "Extend the desktop across all displays", false),
            ("mirror", "Mirror the primary display on all others", true),
        ] {
            self.rows.push(
                Row::choice(id, t(label), mirrored == mirror, usable && on > 1)
                    .in_group("arrangement"),
            );
            self.presses.insert(
                id.into(),
                Press::Edit(primary.connector.clone(), Edit::Mirror { on: mirror }),
            );
        }
        if !several {
            self.text(
                "arrangement-single",
                t("Connect another display to arrange the two or mirror this one."),
            );
            return;
        }
        for display in displays {
            self.text(
                &format!("position:{}", display.connector),
                position_label(displays, display),
            );
        }
    }

    fn display(&mut self, displays: &[Display], shown: &Display, usable: bool) {
        let connector = &shown.connector;
        let edit = |edit: Edit| Press::Edit(connector.clone(), edit);
        self.rows.push(Row::group_heading(
            "display-group",
            if displays.len() > 1 {
                t("Settings of one display").to_owned()
            } else {
                display_label(displays, connector)
            },
        ));
        if displays.len() > 1 {
            let answers = displays
                .iter()
                .map(|display| {
                    (
                        display.connector.clone(),
                        display_label(displays, &display.connector),
                        Press::Select(display.connector.clone()),
                    )
                })
                .collect();
            let chosen = displays
                .iter()
                .position(|display| display.connector == *connector);
            self.dropdown("display", "Display", answers, chosen, true);
        }
        let on = displays.iter().filter(|display| display.enabled).count();
        let last = shown.enabled && on == 1;
        self.check(
            "enabled",
            "Use this display",
            shown.enabled,
            usable && !last,
            edit(Edit::Enabled { on: !shown.enabled }),
        );
        if last {
            self.text("enabled-last", t("At least one display has to stay on."));
        }
        let usable = usable && shown.enabled;
        // Another display takes the mark over; it cannot be taken off this one.
        self.check(
            "primary",
            "Primary display",
            shown.primary,
            usable && !shown.primary,
            edit(Edit::Primary),
        );
        self.place(displays, shown, usable);
        self.picture(shown, usable, edit);
        self.check(
            "adaptive-sync",
            "Adaptive Sync (variable refresh rate)",
            shown.adaptive_sync,
            usable && shown.adaptive_sync_available && !shown.mirrored,
            edit(Edit::AdaptiveSync {
                on: !shown.adaptive_sync,
            }),
        );
        self.text(
            "adaptive-sync-about",
            t(if shown.adaptive_sync_refused {
                "The display refused to vary its refresh rate."
            } else if shown.adaptive_sync_available {
                "The display keeps step with a game or video that fills it."
            } else {
                "This display cannot vary its refresh rate."
            }),
        );
        self.check(
            "menu-bar",
            "Menu bar on this display",
            shown.menu_bar,
            usable && !shown.primary && !shown.mirrored,
            edit(Edit::MenuBar {
                on: !shown.menu_bar,
            }),
        );
        let edges = if shown.menu_bar_edges.is_empty() {
            vec![shown.menu_bar_edge]
        } else {
            shown.menu_bar_edges.clone()
        };
        let answers = edges
            .iter()
            .map(|edge| {
                let (value, label) = edge_label(*edge);
                let press = edit(Edit::MenuBarEdge { edge: *edge });
                (value.to_owned(), t(label).to_owned(), press)
            })
            .collect();
        self.dropdown(
            "menu-bar-edge",
            "Menu bar position",
            answers,
            edges.iter().position(|edge| *edge == shown.menu_bar_edge),
            usable && !shown.menu_bar_edges.is_empty(),
        );
    }

    /// Where a display stands, in words that name another one and the side of it.
    fn place(&mut self, displays: &[Display], shown: &Display, usable: bool) {
        let others: Vec<_> = displays
            .iter()
            .filter(|other| other.enabled && other.connector != shown.connector)
            .collect();
        if others.is_empty() || !shown.enabled || displays.iter().any(|one| one.mirrored) {
            return;
        }
        let places: Vec<_> = others
            .iter()
            .flat_map(|other| SIDES.map(|side| (side, &other.connector)))
            .collect();
        let chosen = shown.place.as_ref().and_then(|place| {
            places
                .iter()
                .position(|(side, beside)| *side == place.side && **beside == place.beside)
        });
        let answers = places
            .into_iter()
            .map(|(side, beside)| {
                let (value, key) = side_label(side);
                let edit = Edit::Place {
                    side,
                    beside: beside.clone(),
                };
                (
                    format!("{value}:{beside}"),
                    message(key, &[("display", &display_label(displays, beside))]),
                    Press::Edit(shown.connector.clone(), edit),
                )
            })
            .collect();
        self.dropdown("place", "Position", answers, chosen, usable);
    }

    /// The choices about the picture itself.
    fn picture(&mut self, shown: &Display, usable: bool, edit: impl Fn(Edit) -> Press) {
        // The sharpest first: it is the one most people want.
        let resolutions: Vec<_> = shown.resolutions.iter().rev().collect();
        let answers = resolutions
            .iter()
            .map(|size| {
                (
                    format!("{}x{}", size.width, size.height),
                    size_label(size.width, size.height),
                    edit(Edit::Resolution {
                        width: size.width,
                        height: size.height,
                    }),
                )
            })
            .collect();
        self.dropdown(
            "resolution",
            "Screen resolution",
            answers,
            resolutions
                .iter()
                .position(|size| **size == shown.resolution),
            usable,
        );
        let rates: Vec<_> = shown.refresh_rates.iter().rev().copied().collect();
        let answers = rates
            .iter()
            .map(|rate| {
                (
                    rate.to_string(),
                    rate_label(*rate),
                    edit(Edit::RefreshRate { refresh_mhz: *rate }),
                )
            })
            .collect();
        self.dropdown(
            "refresh-rate",
            "Refresh rate",
            answers,
            rates.iter().position(|rate| *rate == shown.refresh_mhz),
            usable,
        );
        let answers = shown
            .scales
            .iter()
            .map(|percent| {
                (
                    percent.to_string(),
                    message("power-percent", &[("percent", &regional::integer(percent))]),
                    edit(Edit::Scale { percent: *percent }),
                )
            })
            .collect();
        self.dropdown(
            "scale",
            "Scaling",
            answers,
            shown
                .scales
                .iter()
                .position(|percent| *percent == shown.scale_percent),
            usable && !shown.mirrored,
        );
        let answers = shown
            .orientations
            .iter()
            .map(|orientation| {
                let (value, label) = orientation_label(*orientation);
                let press = edit(Edit::Orientation {
                    orientation: *orientation,
                });
                (value.to_owned(), t(label).to_owned(), press)
            })
            .collect();
        self.dropdown(
            "orientation",
            "Orientation",
            answers,
            shown
                .orientations
                .iter()
                .position(|orientation| *orientation == shown.orientation),
            usable,
        );
    }
}

impl Model for Arrangement {
    fn view(&self) -> View {
        let mut rows = self.rows().rows;
        rows.push(Row::button(REFRESH, t("Refresh"), true));
        let notices: Vec<_> = self
            .failures
            .notice()
            .into_iter()
            .chain(self.desktop.problems())
            .collect();
        View {
            title: t("Displays").into(),
            rows,
            notice: (!notices.is_empty()).then(|| notices.join("\n")),
        }
    }

    fn action(&mut self, action: Action) {
        let Action::Activate { id, .. } = action else {
            return;
        };
        self.failures.acted();
        let done = match id.as_str() {
            REFRESH => {
                self.read();
                return;
            }
            APPLY => self.apply(),
            DISCARD => {
                self.draft = None;
                self.read();
                return;
            }
            _ => match self.rows().presses.remove(&id) {
                Some(Press::Select(display)) => {
                    self.selected = Some(display);
                    Ok(())
                }
                Some(Press::Edit(display, edit)) => {
                    // The choice is about this display, whichever one is primary after it.
                    if self.selected.is_none() {
                        self.selected = self.shown().map(|shown| shown.connector.clone());
                    }
                    self.edit(&display, &edit)
                }
                None => Ok(()),
            },
        };
        if let Err(failure) = done {
            self.failures.refuse(failure);
        }
    }

    /// As the tab opens or comes back into view, and while a change is under way. What was chosen
    /// here and not applied stays.
    fn refresh(&mut self) {
        self.read();
    }

    fn refresh_within(&self) -> Option<Duration> {
        self.desktop.refresh_within()
    }

    fn unsaved(&self) -> Option<UnsavedForm> {
        self.draft.as_ref().map(|_| UnsavedForm {
            what: t("the display settings").into(),
            save: APPLY.into(),
        })
    }
}

const SIDES: [Side; 4] = [Side::Left, Side::Right, Side::Above, Side::Below];

fn side_label(side: Side) -> (&'static str, &'static str) {
    match side {
        Side::Left => ("left", "display-left-of"),
        Side::Right => ("right", "display-right-of"),
        Side::Above => ("above", "display-above"),
        Side::Below => ("below", "display-below"),
    }
}

fn edge_label(edge: Edge) -> (&'static str, &'static str) {
    match edge {
        Edge::Bottom => ("bottom", "At the bottom"),
        Edge::Left => ("left", "On the left"),
        Edge::Top => ("top", "At the top"),
        Edge::Right => ("right", "On the right"),
    }
}

fn orientation_label(orientation: Orientation) -> (&'static str, &'static str) {
    match orientation {
        Orientation::Landscape => ("landscape", "Not turned"),
        Orientation::Portrait => ("portrait", "Turned right"),
        Orientation::Inverted => ("inverted", "Upside down"),
        Orientation::PortraitLeft => ("portrait-left", "Turned left"),
    }
}

/// Digits without grouping: a resolution is a name people compare, not a quantity.
fn size_label(width: i32, height: i32) -> String {
    format!("{width} × {height}")
}

fn rate_label(millihertz: i32) -> String {
    let places = if millihertz % 1000 == 0 { 0 } else { 2 };
    let hertz = regional::decimal(f64::from(millihertz) / 1000.0, places);
    format!("{hertz} Hz")
}

/// Where a display stands on the desktop, how much of it it shows, and what marks it.
fn position_label(displays: &[Display], display: &Display) -> String {
    let name = display_label(displays, &display.connector);
    let size = size_label(display.width, display.height);
    let (x, y) = (display.x.to_string(), display.y.to_string());
    let key = if !display.enabled {
        "display-position-off"
    } else if display.mirrored {
        "display-position-mirrored"
    } else if display.primary {
        "display-position-primary"
    } else {
        "display-position"
    };
    let arguments = [
        ("display", name.as_str()),
        ("size", &size),
        ("x", &x),
        ("y", &y),
    ];
    let used = match key {
        "display-position-off" | "display-position-mirrored" => &arguments[..1],
        _ => &arguments[..],
    };
    message(key, used)
}
