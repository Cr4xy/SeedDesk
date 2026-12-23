//! The form's actor owns `Notifications`, keeping desktop calls off paint/input paths.
//! Controls bind to each app's exact source key—never label or list position—so duplicate names or
//! concurrent list updates cannot misdirect a choice.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use seeddesk_app_media::picture::Picture;
use seeddesk_control_ui::form::REFRESH_EVERY;
use seeddesk_control_ui::{Action, Model, Row, UnsavedForm, View};

use super::locale::{format, plural, text};
use super::model::{Controller, Problem};
use super::service::{Application, Mode, Thumbnail};

/// The heading above Do Not Disturb, which the painter hangs the bell beside.
pub(super) const DND: &str = "dnd";
/// What pressing Do Not Disturb does while it is on: the painter reads the
/// displayed state from it, so the bell never disagrees with the words.
pub(super) const DND_OFF: &str = "dnd-off";
const DND_ON: &str = "dnd-on";
/// What every app's heading identity starts with; its key follows.
pub(super) const APP: &str = "app:";
const MODE: &str = "mode:";

const MODES: [(Mode, &str, &str); 3] = [
    (Mode::Alert, "alert", "alert"),
    (Mode::HistoryOnly, "history", "history-only"),
    (Mode::Off, "off", "off"),
];

/// The desktop words its reasons at any length; far more than the notice band
/// has room for is cut.
const LONGEST_NOTICE: usize = 4096;

/// How soon to ask again whether the desktop finished saving a choice, which
/// takes it a moment: the window asks about choices not saved as it closes.
const SAVING: Duration = Duration::from_millis(100);

/// Each listed app's picture, by its key, for the painter. The actor writes
/// it whenever the desktop answers; painting only reads it.
#[derive(Clone, Default)]
pub(super) struct Pictures(Arc<Mutex<BTreeMap<String, Arc<Picture>>>>);

impl Pictures {
    pub(super) fn of(&self, key: &str) -> Option<Arc<Picture>> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .cloned()
    }

    fn replace(&self, pictures: BTreeMap<String, Arc<Picture>>) {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if *held != pictures {
            *held = pictures;
        }
    }
}

/// The desktop's 16 by 16 premultiplied RGBA thumbnail, in the straight
/// ARGB order a canvas draws.
fn picture(thumbnail: &Thumbnail) -> Option<Picture> {
    let straight = |channel: u8, alpha: u8| {
        if alpha == 0 {
            0
        } else {
            ((u32::from(channel) * 255 + u32::from(alpha) / 2) / u32::from(alpha)).min(255)
        }
    };
    let pixels = thumbnail
        .pixels
        .iter()
        .map(|&[red, green, blue, alpha]| {
            (u32::from(alpha) << 24)
                | (straight(red, alpha) << 16)
                | (straight(green, alpha) << 8)
                | straight(blue, alpha)
        })
        .collect();
    Picture::new(16, 16, pixels)
}

pub(super) struct Notifications {
    controller: Controller,
    pictures: Pictures,
    tokens: BTreeMap<String, u64>,
    next_token: u64,
}

impl Notifications {
    pub(super) fn new(pictures: Pictures) -> Self {
        Self::with_controller(Controller::new(), pictures)
    }

    pub(super) fn with_controller(controller: Controller, pictures: Pictures) -> Self {
        let mut model = Self {
            controller,
            pictures,
            tokens: BTreeMap::new(),
            next_token: 0,
        };
        model.synchronize_tokens();
        model
    }

    fn live(&self) -> bool {
        !self.controller.stale() && self.controller.snapshot().is_some()
    }

    /// Never reuse tokens across the page's lifetime so removed sources cannot hijack prior control
    /// IDs.
    fn synchronize_tokens(&mut self) {
        let Some(snapshot) = self.controller.snapshot() else {
            return;
        };
        self.tokens
            .retain(|source, _| snapshot.rows.iter().any(|row| row.source == *source));
        for app in &snapshot.rows {
            if !self.tokens.contains_key(&app.source) {
                let Some(next) = self.next_token.checked_add(1) else {
                    continue;
                };
                self.next_token = next;
                self.tokens.insert(app.source.clone(), next);
            }
        }
    }

    fn key(&self, source: &str) -> Option<String> {
        self.tokens.get(source).map(|token| token.to_string())
    }

    fn listed(&self, key: &str) -> Option<&Application> {
        self.controller
            .snapshot()?
            .rows
            .iter()
            .find(|row| self.key(&row.source).as_deref() == Some(key))
    }

    fn choose(&mut self, word: &str, key: &str) {
        let Some(mode) = MODES
            .into_iter()
            .find_map(|(mode, name, _)| (name == word).then_some(mode))
        else {
            return;
        };
        let Some(app) = self.listed(key) else {
            // No listed app has this key any more: the controller refuses an
            // unlisted source and says so, without asking the desktop.
            self.controller.set_mode("", mode);
            return;
        };
        if app.mode == mode {
            return;
        }
        let source = app.source.clone();
        self.controller.set_mode(&source, mode);
    }

    fn publish_pictures(&self) {
        let pictures = self
            .controller
            .snapshot()
            .map(|snapshot| {
                snapshot
                    .rows
                    .iter()
                    .filter_map(|row| {
                        let picture = picture(row.thumbnail.as_ref()?)?;
                        Some((self.key(&row.source)?, Arc::new(picture)))
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.pictures.replace(pictures);
    }

    fn app_rows(&self, rows: &mut Vec<Row>) {
        let live = self.live();
        let Some(snapshot) = self.controller.snapshot() else {
            let words = if self.controller.problems().next().is_some() {
                "unreadable"
            } else {
                "loading"
            };
            rows.push(Row::text("apps", text(words)));
            return;
        };
        if snapshot.rows.is_empty() && snapshot.offset == 0 {
            rows.push(Row::text("apps", text("empty")));
        }
        for app in &snapshot.rows {
            let Some(key) = self.key(&app.source) else {
                continue;
            };
            let heading = format!("{APP}{key}");
            rows.push(Row::heading(&heading, app.label.clone()));
            if !app.available {
                // Missing details never disable a choice the desktop keeps.
                rows.push(Row::text(
                    &format!("{heading}:missing"),
                    text("app-missing"),
                ));
            }
            for (mode, word, label) in MODES {
                rows.push(
                    Row::choice(
                        format!("{heading}:{word}"),
                        text(label),
                        app.mode == mode,
                        live,
                    )
                    .with_action(format!("{MODE}{word}:{key}"))
                    .in_group(heading.clone()),
                );
            }
        }
        if snapshot.offset > 0 || snapshot.next.is_some() {
            if !snapshot.rows.is_empty() {
                let first = (snapshot.offset + 1).to_string();
                let last = (snapshot.offset + snapshot.rows.len()).to_string();
                rows.push(Row::text(
                    "page",
                    format("page-range", &[("first", &first), ("last", &last)]),
                ));
            }
            rows.push(Row::button(
                "previous",
                text("previous"),
                live && snapshot.offset > 0,
            ));
            rows.push(Row::button(
                "next",
                text("next"),
                live && snapshot.next.is_some(),
            ));
        }
    }

    fn notice(&self) -> Option<String> {
        let problems = self.controller.problems().map(|problem| match problem {
            Problem::Unavailable(detail) => with_detail(text("unavailable"), detail),
            Problem::Unconfirmed(detail) => with_detail(text("unconfirmed"), detail),
            Problem::InvalidReply => text("invalid-reply").to_owned(),
            Problem::InvalidSelection => text("invalid-selection").to_owned(),
            Problem::Refused(detail) => with_detail(text("desktop-problem"), detail),
        });
        let unsaved = (!self.controller.stale()
            && self
                .controller
                .snapshot()
                .is_some_and(|snapshot| snapshot.unsaved && !snapshot.saving))
        .then(|| text("unsaved").to_owned());
        let notice = problems.chain(unsaved).collect::<Vec<_>>().join(" ");
        (!notice.is_empty()).then(|| bounded(notice, LONGEST_NOTICE))
    }
}

fn with_detail(heading: &str, detail: &str) -> String {
    if detail.is_empty() {
        heading.to_owned()
    } else {
        format!("{heading} {detail}")
    }
}

/// `words` cut at a character boundary to fit `limit` bytes, saying so.
fn bounded(mut words: String, limit: usize) -> String {
    if words.len() <= limit {
        return words;
    }
    let mut end = limit - '…'.len_utf8();
    while !words.is_char_boundary(end) {
        end -= 1;
    }
    words.truncate(end);
    words.push('…');
    words
}

impl Model for Notifications {
    fn view(&self) -> View {
        let snapshot = self.controller.snapshot();
        let live = self.live();
        let quiet = snapshot.is_some_and(|snapshot| snapshot.do_not_disturb);
        let mut rows = vec![
            Row::heading(DND, text("dnd-heading")),
            Row::button(
                "dnd-switch",
                text(if quiet { "dnd-is-on" } else { "dnd-is-off" }),
                live,
            )
            .with_action(if quiet { DND_OFF } else { DND_ON }),
            Row::text("dnd-detail", text("dnd-detail")),
            Row::text("modes", text("modes")),
        ];
        if live && snapshot.is_some_and(|snapshot| snapshot.saving) {
            rows.push(Row::text("saving", text("saving")));
        }
        self.app_rows(&mut rows);
        rows.push(Row::text("system", text("system-notices")));
        if let Some(count) = snapshot
            .map(|snapshot| snapshot.unclassified)
            .filter(|count| *count > 0)
        {
            rows.push(Row::text(
                "unclassified",
                plural(
                    "unclassified",
                    count as u64,
                    &[("count", &count.to_string())],
                ),
            ));
        }
        if live && snapshot.is_some_and(|snapshot| snapshot.unsaved && !snapshot.saving) {
            rows.push(Row::button("retry", text("retry-saving"), true));
        }
        rows.push(Row::button("refresh", text("refresh"), true));
        View {
            title: text("title").into(),
            rows,
            notice: self.notice(),
        }
    }

    fn action(&mut self, action: Action) {
        let Action::Activate { id, .. } = action else {
            return;
        };
        self.controller.acted();
        match id.as_str() {
            DND_ON => self.controller.set_do_not_disturb(true),
            DND_OFF => self.controller.set_do_not_disturb(false),
            "previous" => self.controller.previous_page(),
            "next" => self.controller.next_page(),
            "retry" => self.controller.retry(),
            "refresh" => self.controller.refresh(),
            other => {
                let Some((word, key)) = other
                    .strip_prefix(MODE)
                    .and_then(|rest| rest.split_once(':'))
                else {
                    return;
                };
                self.choose(word, key);
            }
        }
        self.synchronize_tokens();
        self.publish_pictures();
    }

    fn refresh(&mut self) {
        self.controller.refresh();
        self.synchronize_tokens();
        self.publish_pictures();
    }

    fn refresh_within(&self) -> Option<Duration> {
        let saving = self
            .controller
            .snapshot()
            .is_some_and(|snapshot| snapshot.saving);
        Some(if saving && self.live() {
            SAVING
        } else {
            REFRESH_EVERY
        })
    }

    /// A choice still being saved, or one the desktop could not save, is not
    /// on disk yet; saving presses the same **Retry saving** the page offers.
    fn unsaved(&self) -> Option<UnsavedForm> {
        self.controller
            .snapshot()
            .is_some_and(|snapshot| snapshot.unsaved || snapshot.saving)
            .then(|| UnsavedForm {
                what: text("unsaved-what").into(),
                save: "retry".into(),
            })
    }
}
