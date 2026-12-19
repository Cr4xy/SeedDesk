//! Access to individual closed-window drafts. Reads and explicit deletion use
//! the existing filesystem lane; opening keeps each record in its own window.
use super::*;
use crate::ui::skins::{self, looks};
use crate::{
    draw_centered_text, draw_text, manager_content_column, mutator_theme, themed_text, Area,
    Canvas, Font,
};
use seeddesk_locale::{messages::OwnedMessage, presentation};
use seeddesk_ui::appearance::skin::{Family, Look, State};

#[derive(Clone, Debug)]
pub(crate) struct RecoveryRecord {
    pub(crate) identity: String,
    /// Original English description; retained unchanged for canonical readers.
    pub(crate) description: String,
    presentation: Option<RecoveryPresentation>,
}

#[derive(Clone, Debug)]
struct RecoveryPresentation {
    saved_unix_ms: Option<u64>,
    facts: Vec<OwnedMessage>,
}

impl RecoveryRecord {
    #[cfg(test)]
    pub(crate) fn raw(identity: String, description: String) -> Self {
        Self {
            identity,
            description,
            presentation: None,
        }
    }

    pub(crate) fn display_description(&self) -> String {
        let Some(source) = &self.presentation else {
            return self.description.clone();
        };
        let mut text = match source.saved_unix_ms {
            Some(saved) => crate::localization::format_message(
                "recovery.saved",
                &[("timestamp", &crate::manager_event_timestamp(saved))],
            ),
            None => crate::localization::text("recovery.saved_unknown").to_owned(),
        };
        for fact in &source.facts {
            text.push(' ');
            text.push_str(
                &fact
                    .render(presentation::preferences().language)
                    .expect("validated bounded recovery fact"),
            );
        }
        text
    }
}

fn recovery_fact(key: &'static str) -> OwnedMessage {
    OwnedMessage::new(&crate::localization::CATALOG, key, &[], None)
}

fn recovery_count(key: &'static str, count: usize) -> OwnedMessage {
    OwnedMessage::new(
        &crate::localization::CATALOG,
        key,
        &[("count", &count.to_string())],
        Some(count as u64),
    )
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RecoveryRecords {
    pub(crate) rows: Vec<RecoveryRecord>,
    pub(crate) busy: bool,
    pub(crate) error: Option<Notice>,
    pub(crate) scroll: i32,
    stable:
        std::rc::Rc<std::cell::RefCell<seeddesk_ui::stable_list::StableList<Vec<RecoveryRecord>>>>,
}

fn read_records(store: &ChatStore, own: &str) -> Result<Vec<RecoveryRecord>> {
    let mut records = Vec::new();
    for (modified, identity) in crate::available_frontend_recoveries(store)? {
        if identity == own {
            continue;
        }
        let lease = crate::try_claim_frontend_recovery(store, &identity);
        if matches!(lease, Ok(None)) {
            continue;
        }
        let mut parts = Vec::new();
        let mut facts = Vec::new();
        match crate::read_frontend_draft_file(store, &identity) {
            Ok(saved) => {
                if saved.broadcast.is_some() {
                    parts.push("shared message".to_owned());
                    facts.push(recovery_fact("recovery.shared"));
                }
                if !saved.chats.is_empty() {
                    facts.push(recovery_count("recovery.chat_drafts", saved.chats.len()));
                    parts.push(if saved.chats.len() == 1 {
                        "1 chat draft".to_owned()
                    } else {
                        format!("{} chat drafts", saved.chats.len())
                    });
                }
                let answers: usize = saved
                    .questions
                    .values()
                    .map(|question| {
                        question
                            .answers
                            .iter()
                            .filter(|answer| {
                                answer.choice.is_some()
                                    || !answer.editor.text.is_empty()
                                    || !answer.editor.pictures.is_empty()
                            })
                            .count()
                    })
                    .sum();
                if answers > 0 {
                    facts.push(recovery_count("recovery.answers", answers));
                    parts.push(if answers == 1 {
                        "1 question answer".to_owned()
                    } else {
                        format!("{} question answers", answers)
                    });
                }
            }
            Err(_) => {
                parts.push("unsent drafts could not be read".to_owned());
                facts.push(recovery_fact("recovery.unreadable_drafts"));
            }
        }
        match super::wishlist_drafts::read_wishlist_recovery(store, &identity) {
            Ok(saved) if saved.draft_count() > 0 => {
                facts.push(recovery_count("recovery.wishlist", saved.draft_count()));
                parts.push(if saved.draft_count() == 1 {
                    "1 wishlist comment".to_owned()
                } else {
                    format!("{} wishlist comments", saved.draft_count())
                });
            }
            Ok(_) => {}
            Err(_) => {
                parts.push("wishlist comments could not be read".to_owned());
                facts.push(recovery_fact("recovery.unreadable_wishlist"));
            }
        }
        if lease.is_err() {
            facts.push(recovery_fact("recovery.ownership_unknown"));
            parts.push(
                "it could not be checked whether another window is using these drafts".to_owned(),
            );
        }
        if parts.is_empty() {
            continue;
        }
        let when = modified
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|duration| {
                format!(
                    "Saved {}",
                    crate::manager_event_timestamp(
                        duration.as_millis().min(u64::MAX as u128) as u64
                    )
                )
            })
            .unwrap_or_else(|| "Saved time unavailable".to_owned());
        records.try_reserve(1)?;
        records.push(RecoveryRecord {
            identity,
            description: format!("{when}: {}", parts.join(", ")),
            presentation: Some(RecoveryPresentation {
                saved_unix_ms: modified
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64),
                facts,
            }),
        });
    }
    Ok(records)
}

pub(crate) fn recovery_heading_top(sidebar: i32, width: i32, page_top: i32) -> i32 {
    crate::backup_layout(sidebar, width, page_top).status_baseline
        + seeddesk_ui::appearance::metric(48)
}

fn row_geometry(sidebar: i32, width: i32) -> (i32, i32) {
    manager_content_column(sidebar, width)
}

pub(crate) struct RecoveryRowLayout {
    pub(crate) lines: Vec<String>,
    pub(crate) line_height: i32,
    pub(crate) stride: i32,
}

pub(crate) fn recovery_row_layout(
    font: &Font,
    record: &RecoveryRecord,
    room: i32,
) -> RecoveryRowLayout {
    let size = themed_text(|typography| typography.settings.backup_status);
    let lines = crate::wrap_text(font, &record.display_description(), room.max(1), size);
    let line_height = seeddesk_ui::appearance::metric(16)
        .max((size.ceil() as i32).saturating_add(seeddesk_ui::appearance::metric(4)));
    let stride = line_height
        .saturating_mul(lines.len().max(1).min(i32::MAX as usize) as i32)
        .saturating_add(seeddesk_ui::appearance::metric(52));
    RecoveryRowLayout {
        lines,
        line_height,
        stride,
    }
}

pub(crate) fn recovery_action_area(
    font: &Font,
    sidebar: i32,
    width: i32,
    page_top: i32,
    records: &[RecoveryRecord],
    index: usize,
    discard: bool,
) -> Area {
    let (left, room) = row_geometry(sidebar, width);
    let offset = records
        .iter()
        .take(index + 1)
        .fold(0_i32, |offset, record| {
            offset.saturating_add(recovery_row_layout(font, record, room).stride)
        });
    let top = recovery_heading_top(sidebar, width, page_top)
        + seeddesk_ui::appearance::metric(38)
        + offset;
    let half = (room - seeddesk_ui::appearance::metric(8)).max(2) / 2;
    Area {
        x: left
            + if discard {
                half + seeddesk_ui::appearance::metric(8)
            } else {
                0
            },
        y: top - seeddesk_ui::appearance::metric(40),
        width: half,
        height: seeddesk_ui::appearance::metric(30),
    }
}

pub(crate) fn recovery_records_bottom(
    font: &Font,
    sidebar: i32,
    width: i32,
    page_top: i32,
    records: &[RecoveryRecord],
) -> i32 {
    let room = row_geometry(sidebar, width).1;
    recovery_heading_top(sidebar, width, page_top)
        + seeddesk_ui::appearance::metric(44)
        + records.iter().fold(0_i32, |offset, record| {
            offset.saturating_add(recovery_row_layout(font, record, room).stride)
        })
}

pub(crate) fn render_recovery_records(
    canvas: &mut Canvas<'_>,
    font: &Font,
    sidebar: i32,
    width: i32,
    page_top: i32,
    height: i32,
    records: &RecoveryRecords,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = &theme.typography().settings;
    let (left, room) = row_geometry(sidebar, width);
    let heading = recovery_heading_top(sidebar, width, page_top);
    draw_text(
        canvas,
        font,
        left,
        heading,
        crate::localization::text("recovery.heading"),
        seeddesk_ui::appearance::text_pixels(16.0),
        theme.color(palette.settings.heading),
    );
    if let Some(error) = &records.error {
        let error_size = theme.text(typography.error);
        draw_text(
            canvas,
            font,
            left,
            heading + seeddesk_ui::appearance::metric(20),
            &crate::fit_text_prefix(font, error, room, error_size),
            error_size,
            theme.color(palette.settings.error),
        );
    } else if records.busy || records.rows.is_empty() {
        draw_text(
            canvas,
            font,
            left,
            heading + seeddesk_ui::appearance::metric(20),
            if records.busy {
                crate::localization::text("recovery.busy")
            } else {
                crate::localization::text("recovery.empty")
            },
            theme.text(typography.caption),
            theme.color(palette.settings.servers_note),
        );
    }
    let button = Look::new(Family::Mutator)
        .rest(looks::color(theme.color(palette.button.plain)))
        .disabled(looks::color(theme.color(palette.button.disabled)))
        .corners(looks::corners(theme.shape().settings.button));
    let status_size = theme.text(typography.backup_status);
    let status_color = theme.color(palette.settings.backup_status);
    let button_size = theme.text(typography.button);
    let button_text_color = theme.color(if records.busy {
        palette.button.on_disabled
    } else {
        palette.button.on_plain
    });
    let mut next_top = heading + seeddesk_ui::appearance::metric(38);
    for (index, record) in records.rows.iter().enumerate() {
        let top = next_top;
        let layout = recovery_row_layout(font, record, room);
        let stride = layout.stride;
        next_top = next_top.saturating_add(stride);
        if top + stride < 0 || top > height {
            continue;
        }
        for (line, part) in layout.lines.iter().enumerate() {
            draw_text(
                canvas,
                font,
                left,
                top + seeddesk_ui::appearance::metric(14)
                    + (line.min(i32::MAX as usize) as i32).saturating_mul(layout.line_height),
                part,
                status_size,
                status_color,
            );
        }
        for (discard, label) in [
            (false, crate::localization::text("recovery.open")),
            (true, crate::localization::text("recovery.discard")),
        ] {
            let area = recovery_action_area(
                font,
                sidebar,
                width,
                page_top,
                &records.rows,
                index,
                discard,
            );
            skins::on(canvas).button(area, &button, State::REST.disabled(records.busy));
            draw_centered_text(
                canvas,
                font,
                area.x + area.width / 2,
                area.y + area.height / 2 + 4,
                label,
                button_size,
                button_text_color,
            );
        }
    }
}

impl Mutator {
    pub(super) fn refresh_recovery_presentation(&mut self) {
        if let Some(notice) = &mut self.settings.recovery.error {
            if let Err(error) = notice.refresh() {
                let _ = diagnostic_line(format!(
                    "mutator_recovery_error_locale_refresh_failed {error}\n"
                ));
            }
        }
    }

    pub(super) fn refresh_recovery_records(&mut self) {
        if self.settings.recovery.busy {
            return;
        }
        self.settings.recovery.busy = true;
        let store = self.chat_store.clone();
        let identity = self
            .guardian_hosts
            .as_ref()
            .map(|guardian| guardian.frontend_draft_identity().to_owned())
            .unwrap_or_default();
        let queued = self.filesystem(
            "recovery records".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Reading saved windows…",
            ),
            move || read_records(&store, &identity),
            |window, result| {
                match result {
                    Ok(rows) => {
                        window.poll_recovery_records();
                        if let Some(rows) = window.settings.recovery.stable.borrow_mut().offer(rows)
                        {
                            window.settings.recovery.rows = rows;
                            window.settings.recovery.busy = false;
                        }
                        window.settings.recovery.error = None;
                    }
                    Err(error) => {
                        window.settings.recovery.busy = false;
                        window.settings.recovery.error = Some(Notice::navigation_detail(
                            "recovery.error.read",
                            format!("{error:#}"),
                        ));
                    }
                }
                window.frames.invalidate();
            },
        );
        if queued.is_err() {
            self.settings.recovery.busy = false;
        }
        self.disk_error(queued);
    }

    pub(super) fn poll_recovery_records(&mut self) {
        let held = matches!(
            self.buttons.armed(),
            Some(PressKey::Target(
                ClickTarget::OpenRecoveryRecord(_) | ClickTarget::DiscardRecoveryRecord(_)
            ))
        );
        if held {
            self.settings.recovery.stable.borrow_mut().press(());
        } else {
            self.settings.recovery.stable.borrow_mut().release();
        }
        let over = self.settings_open
            && self.settings.page == SettingsPage::Backup
            && self.pointer_position.is_some_and(|(x, y)| {
                x >= f64::from(self.sidebar_width)
                    && y >= f64::from(
                        crate::recovery_heading_top(
                            self.sidebar_width,
                            self.width as i32,
                            crate::settings_page_content_top(
                                self.sidebar_width,
                                self.width as i32,
                                self.content_top(),
                            ),
                        ) - self.settings.recovery.scroll,
                    )
            });
        if let Some(rows) = self.settings.recovery.stable.borrow_mut().pointer(over) {
            self.settings.recovery.rows = rows;
            self.settings.recovery.busy = false;
            self.frames.invalidate();
        }
    }

    pub(super) fn open_recovery_record(&mut self, index: usize) {
        if self.settings.recovery.busy {
            return;
        }
        let Some(identity) = self
            .settings
            .recovery
            .rows
            .get(index)
            .map(|row| row.identity.clone())
        else {
            return;
        };
        if let Err(error) = self.auxiliary_children.try_reserve(1) {
            self.notice = Some(Notice::navigation_detail(
                "notice.could_not_open_these_drafts_4150dc",
                format!("{error}"),
            ));
            return;
        }
        self.settings.recovery.busy = true;
        let store = self.chat_store.clone();
        let queued = self.filesystem(
            "opening recovery".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Opening saved drafts…",
            ),
            move || {
                crate::read_frontend_draft_file(&store, &identity)?;
                super::wishlist_drafts::read_wishlist_recovery(&store, &identity)?;
                let mut command = super::auxiliary::auxiliary_window_command(
                    &format!("--seeddesk-mutator-recover={identity}"),
                    None,
                )?;
                command.stdin(std::process::Stdio::null());
                command.spawn().context("open recovered Mutator window")
            },
            |window, result| {
                window.settings.recovery.busy = false;
                match result {
                    Ok(child) => {
                        window.auxiliary_children.push(child);
                        window.refresh_recovery_records();
                    }
                    Err(error) => {
                        window.settings.recovery.error = Some(Notice::navigation_detail(
                            "recovery.error.open",
                            format!("{error:#}"),
                        ))
                    }
                }
                window.frames.invalidate();
            },
        );
        if queued.is_err() {
            self.settings.recovery.busy = false;
        }
        self.disk_error(queued);
    }

    pub(super) fn discard_recovery_record(&mut self, index: usize) {
        if self.settings.recovery.busy {
            return;
        }
        let Some(identity) = self
            .settings
            .recovery
            .rows
            .get(index)
            .map(|row| row.identity.clone())
        else {
            return;
        };
        self.settings.recovery.busy = true;
        let store = self.chat_store.clone();
        let queued = self.filesystem(
            "discarding recovery".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Discarding these saved drafts…",
            ),
            move || crate::discard_frontend_recovery(&store, &identity),
            |window, result| {
                window.settings.recovery.busy = false;
                match result {
                    Ok(()) => window.refresh_recovery_records(),
                    Err(error) => {
                        window.settings.recovery.error = Some(Notice::navigation_detail(
                            "recovery.error.discard",
                            format!("{error:#}"),
                        ))
                    }
                }
                window.frames.invalidate();
            },
        );
        if queued.is_err() {
            self.settings.recovery.busy = false;
        }
        self.disk_error(queued);
    }
}
