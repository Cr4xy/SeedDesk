use super::*;
use seeddesk_ui::appearance::skin;

/// Draws a pointer-opaque, full-output curtain hiding running windows while locked; the broker also
/// blocks all pointer motion, presses, and wheels on the exclusive plane.
/// `skin::curtain` always lays down a complete opaque sheet regardless of theme.
pub(super) fn push_curtain(elements: &mut Vec<SolidSceneElement>, grid: OutputGrid, output: Rect) {
    skin::curtain(
        &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
        &shell_theme(),
        area(output),
        &curtain_look(),
    );
}

pub(super) fn trusted_inhibitor_labels(state: &DesktopState) -> Vec<String> {
    logout_inhibitors(state)
        .map(|inhibitor| inhibitor.application_id.as_str())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .take(3)
        .filter_map(|application_id| {
            declared_program(application_id).map(|program| program.label.to_string())
        })
        .collect()
}

pub(super) fn inhibitor_sentence(
    state: &DesktopState,
    directive: SessionDirective,
) -> Option<String> {
    let count = logout_inhibitor_count(state);
    let overflow = state.application_session_control.capacity_exhausted;
    if count == 0 && !overflow {
        return None;
    }
    let labels = trusted_inhibitor_labels(state);
    let applications = match labels.as_slice() {
        [] => ui_static("An application").to_owned(),
        [one] => one.clone(),
        [one, two] => ui_format("{one} and {two}", &[("one", one), ("two", two)]),
        [one, two, ..] => ui_format(
            "{one}, {two}, and other applications",
            &[("one", one), ("two", two)],
        ),
    };
    let action = session_end_labels(directive).noun;
    Some(if overflow && count == 0 {
        ui_format(
            "Additional applications reported {action} blockers.",
            &[("action", action)],
        )
    } else {
        ui_format(
            if overflow {
                "{applications} asked SeedDesk to delay {action} ({count} shown, with additional blockers)."
            } else {
                "{applications} asked SeedDesk to delay {action} ({count} active)."
            },
            &[
                ("applications", &applications),
                ("action", action),
                ("count", &count.to_string()),
            ],
        )
    })
}

pub(super) fn shutdown_waiting_sentence(
    state: &DesktopState,
    transaction: &ShutdownTransaction,
    directive: SessionDirective,
) -> String {
    let mut parts = Vec::new();
    if !state.windows.is_empty() {
        parts.push(ui_count(
            "{count} application windows",
            state.windows.len() as u64,
        ));
    }
    if !state.captures.is_empty() {
        parts.push(ui_count("{count} recordings", state.captures.len() as u64));
    }
    // The stream is over well before the file is where it belongs, and this
    // step now holds the transaction open, so it is named rather than left as
    // an unexplained pause between the last recording and the power going off.
    if recording_job_running(state) {
        parts.push(ui_static("1 recording being written").to_owned());
    }
    let inhibitors = logout_inhibitor_count(state);
    if inhibitors > 0 {
        parts.push(ui_count("{count} shutdown requests", inhibitors));
    }
    let participants = state
        .application_session_control
        .participants
        .iter()
        .filter(|participant| {
            !participant_is(
                participant,
                transaction.transaction,
                ParticipantState::EndApproved,
            )
        })
        .map(|participant| u64::from(participant.count))
        .sum::<u64>();
    if participants > 0 {
        parts.push(ui_count("{count} application responses", participants));
    }
    if transaction.capacity_exhausted {
        parts.push(ui_static("additional windows").to_owned());
    }
    if state.application_session_control.capacity_exhausted {
        parts.push(ui_static("additional application blockers").to_owned());
    }
    match parts.as_slice() {
        [] => session_end_labels(directive).final_step.to_owned(),
        [one] => ui_format("Waiting for {one}.", &[("one", one)]),
        [one, two] => ui_format(
            "Waiting for {one} and {two}.",
            &[("one", one), ("two", two)],
        ),
        [one, two, rest @ ..] => ui_format(
            "Waiting for {one}, {two}, and {count} more items.",
            &[
                ("one", one),
                ("two", two),
                ("count", &rest.len().to_string()),
            ],
        ),
    }
}

pub(super) fn push_shutdown_button(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    rectangle: Rect,
    label: &str,
    selected: bool,
    draws_text: bool,
) {
    skin::button(
        &mut ScenePainter::solids(elements, grid)
            .claiming(Claim::Ground)
            .edge_under_face(),
        &shell_theme(),
        area(rectangle),
        &session_button_look(),
        skin::State::REST.selected(selected),
    );
    if draws_text {
        let label = fitted_text(body_font(), label, (rectangle.width - 8).max(0));
        push_button_label(elements, grid, &label, rectangle, text_rgba());
    }
}

pub(super) const SHUTDOWN_CONFIRMATION_DRAW: WidgetSite = widget_site!(Draw);

pub(super) fn push_shutdown_confirmation(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    confirmation: &ShutdownConfirmation,
    directive: SessionDirective,
    detail: SceneDetail,
) {
    for output in state.outputs.iter().copied() {
        push_curtain(elements, grid_over(state, output), output);
    }
    let index = shutdown_output_index(state, confirmation.output);
    let Some(output) = state.outputs.get(index).copied() else {
        return;
    };
    let Some(layout) = shutdown_confirmation_layout(output) else {
        return;
    };
    let grid = OutputGrid::of(state, index);
    skin::dialog(
        &mut ScenePainter::solids(elements, grid)
            .claiming(Claim::Ground)
            .edge_under_face(),
        &shell_theme(),
        area(layout.panel),
        &prompt_look(),
    );
    let draws_text = detail.draws_controls();
    let labels = session_end_labels(directive);
    if draws_text {
        let text_area = Rect {
            x: layout.panel.x + shutdown_panel_padding(),
            y: layout.panel.y + shutdown_panel_padding(),
            width: (layout.panel.width - shutdown_panel_padding() * 2).max(0),
            height: (layout.cancel.y - layout.panel.y - shutdown_panel_padding() * 2).max(0),
        };
        let mut y = text_area.y;
        push_centered_text(
            elements,
            grid,
            heading_font(),
            labels.question,
            text_area,
            y,
            text_rgba(),
        );
        y += heading_font().line_height + 14;
        let lines = if generation_state(state).locked() {
            locked_confirmation_lines()
        } else {
            confirmation_lines(state, directive)
        };
        let line_step = body_font().line_height + 7;
        let mut remaining = usize::try_from(
            (text_area.bottom() - y + line_step - body_font().line_height).max(0) / line_step,
        )
        .unwrap_or(0);
        for sentence in lines.into_iter().take(3) {
            if remaining == 0 {
                break;
            }
            for line in wrapped_words(body_font(), &sentence, text_area.width, remaining) {
                push_centered_text(
                    elements,
                    grid,
                    body_font(),
                    &line,
                    text_area,
                    y,
                    text_rgba(),
                );
                y += line_step;
                remaining -= 1;
            }
        }
    }
    push_shutdown_button(
        elements,
        grid,
        layout.cancel,
        ui_static("Cancel"),
        confirmation.choice == ShutdownConfirmationChoice::Cancel
            || layout.cancel.contains(state.pointer),
        draws_text,
    );
    push_shutdown_button(
        elements,
        grid,
        layout.shutdown,
        labels.action,
        confirmation.choice == ShutdownConfirmationChoice::ShutDown
            || layout.shutdown.contains(state.pointer),
        draws_text,
    );
}

fn confirmation_lines(state: &DesktopState, directive: SessionDirective) -> Vec<String> {
    let mut lines =
        vec![
            ui_static("Open applications will be asked to close and may ask you to save work.")
                .to_owned(),
        ];
    if !state.captures.is_empty() {
        lines.push(if state.captures.len() == 1 {
            ui_static("A recording is active. SeedDesk will finish its file first.").to_owned()
        } else {
            ui_format(
                "{count} recordings are active. SeedDesk will finish their files first.",
                &[("count", &state.captures.len().to_string())],
            )
        });
    }
    if let Some(inhibitor) = inhibitor_sentence(state, directive) {
        lines.push(inhibitor);
    }
    let participants = end_session_participant_count(state);
    if participants > 0 && lines.len() < 3 {
        lines.push(if participants == 1 {
            ui_static("One application can report when it is ready.").to_owned()
        } else {
            ui_format(
                "{count} applications can report when they are ready.",
                &[("count", &participants.to_string())],
            )
        });
    }
    if state.captures.is_empty() && logout_inhibitor_count(state) == 0 && participants == 0 {
        lines.push(ui_static("Cancel leaves the desktop exactly as it is.").to_owned());
    }
    lines
}

/// Privacy invariant: on the lock screen, omit open programs, active recordings, and inhibitors so
/// nothing behind the curtain is disclosed to someone at the machine.
pub(super) fn locked_confirmation_lines() -> Vec<String> {
    vec![
        ui_static("Open applications will be asked to close and may ask you to save work.")
            .to_owned(),
        ui_static("Unlock to answer them. Cancel returns to the lock screen.").to_owned(),
    ]
}

pub(super) const SHUTDOWN_PROGRESS_DRAW: WidgetSite = widget_site!(Draw);

pub(super) fn push_shutdown_progress(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    transaction: &ShutdownTransaction,
    directive: SessionDirective,
    detail: SceneDetail,
) {
    let index = shutdown_output_index(state, transaction.output);
    let Some(output) = state.outputs.get(index).copied() else {
        return;
    };
    let Some(layout) = shutdown_progress_layout(output, transaction.stage) else {
        return;
    };
    let grid = OutputGrid::of(state, index);
    skin::dialog(
        &mut ScenePainter::solids(elements, grid)
            .claiming(Claim::Ground)
            .edge_under_face(),
        &shell_theme(),
        area(layout.panel),
        &prompt_look(),
    );
    let draws_text = detail.draws_controls();
    let labels = session_end_labels(directive);
    if draws_text {
        let text_area = Rect {
            x: layout.panel.x + shutdown_panel_padding(),
            y: layout.panel.y + 10,
            width: (layout.panel.width - shutdown_panel_padding() * 2).max(0),
            height: (layout.cancel.y - layout.panel.y - 14).max(0),
        };
        // In front of the lock screen the plate says how far the end has come
        // and nothing of what is holding it: what is open behind the curtain
        // is for whoever unlocks it to see.
        let locked = generation_state(state).locked();
        let title = match transaction.stage {
            ShutdownProgressStage::Grace => labels.progress,
            ShutdownProgressStage::NeedsAttention if locked => labels.delayed,
            ShutdownProgressStage::NeedsAttention if !state.windows.is_empty() => {
                ui_static("Some applications are still open")
            }
            ShutdownProgressStage::NeedsAttention
                if !state.captures.is_empty() || recording_job_running(state) =>
            {
                ui_static("A recording is still finishing")
            }
            ShutdownProgressStage::NeedsAttention => labels.delayed,
        };
        let title = fitted_text(heading_font(), title, text_area.width);
        push_text(
            elements,
            grid,
            heading_font(),
            &title,
            text_area.x,
            text_area.y,
            text_rgba(),
        );
        let waiting = if locked {
            ui_static("Unlock to see what is still open.").to_owned()
        } else {
            shutdown_waiting_sentence(state, transaction, directive)
        };
        let waiting = fitted_text(detail_font(), &waiting, text_area.width);
        push_text(
            elements,
            grid,
            detail_font(),
            &waiting,
            text_area.x,
            text_area.y + body_font().line_height + 5,
            lock_dim_text_rgba(),
        );
        if transaction.stage == ShutdownProgressStage::NeedsAttention {
            let candid = fitted_text(
                detail_font(),
                ui_static(
                    "Cancel stops this attempt; applications already closed cannot be reopened.",
                ),
                text_area.width,
            );
            push_text(
                elements,
                grid,
                detail_font(),
                &candid,
                text_area.x,
                text_area.y + body_font().line_height + detail_font().line_height + 10,
                lock_dim_text_rgba(),
            );
        }
    }
    if let Some(wait) = layout.wait {
        push_shutdown_button(
            elements,
            grid,
            wait,
            ui_static("Wait"),
            wait.contains(state.pointer),
            draws_text,
        );
    }
    push_shutdown_button(
        elements,
        grid,
        layout.cancel,
        labels.cancel,
        layout.cancel.contains(state.pointer),
        draws_text,
    );
    if let Some(anyway) = layout.anyway {
        push_shutdown_button(
            elements,
            grid,
            anyway,
            labels.force,
            anyway.contains(state.pointer),
            draws_text,
        );
    }
}

/// Geometry for one output's lock prompt, laid out from the center outward in whole logical pixels
/// so the passphrase field stays centered and consistently sized across displays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LockLayout {
    pub(super) clock: i32,
    pub(super) date: i32,
    pub(super) user: i32,
    pub(super) field: Rect,
    pub(super) answer: i32,
    /// Box below the answer line for paged PAM prompts and messages; always reserved even without
    /// an active conversation so late hardware prompts never shift the input field.
    pub(super) messages: Rect,
    pub(super) keyboard: Rect,
    /// The plate the forecast card stands on, when there is a card to draw and
    /// this screen has the room to hold one under the prompt. Nothing about
    /// the prompt above depends on it being there.
    pub(super) forecast: Option<Rect>,
}

pub(super) fn lock_prompt_height() -> i32 {
    let s = shell_spacing();
    lock_clock_font().line_height
        + shell_px(s.lock_clock_gap)
        + body_font().line_height
        + shell_px(s.lock_date_gap)
        + body_font().line_height
        + shell_px(s.lock_user_gap)
        + shell_px(s.lock_field_height)
        + shell_px(s.lock_answer_gap)
        + body_font().line_height
        + lock_message_height()
}

/// One drawn line of PAM's text, and how many of them the block holds before
/// the rest of it has to be paged with PgUp and PgDn.
pub(super) fn lock_message_row_height() -> i32 {
    detail_font().line_height + 7
}
pub(super) const LOCK_MESSAGE_ROWS: i32 = 4;
pub(super) const LOCK_MESSAGE_GAP: i32 = 8;
pub(super) fn lock_message_height() -> i32 {
    LOCK_MESSAGE_GAP + LOCK_MESSAGE_ROWS * lock_message_row_height()
}

pub(super) fn lock_prompt_and_forecast_height() -> i32 {
    lock_prompt_height() + lock_forecast_gap() + lock_forecast_height()
}

/// Forecast card is shown only when data exists and the display fits both prompt and card with
/// margins; prompt placement and visibility never depend on the card.
fn lock_forecast_fits(output: Rect) -> bool {
    lock_forecast().is_some()
        && output.height >= lock_prompt_and_forecast_height() + lock_forecast_margin() * 2
        && output.width >= lock_forecast_width() + lock_forecast_margin() * 2
}

pub(super) fn lock_layout(output: Rect) -> Option<LockLayout> {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let s = shell_spacing();
    let width = shell_px(s.lock_field_width).min(output.width - shell_px(s.lock_field_margin) * 2);
    if width < shell_px(s.lock_field_min_width) || output.height < lock_prompt_height() {
        return None;
    }
    // The whole column is centered, prompt and card together, so a screen
    // showing both puts the field a little higher rather than pushing the card
    // off the bottom edge.
    let shows_forecast = lock_forecast_fits(output);
    let column = if shows_forecast {
        lock_prompt_and_forecast_height()
    } else {
        lock_prompt_height()
    };
    let clock = output.y + (output.height - column) / 2;
    let date = clock + lock_clock_font().line_height + shell_px(s.lock_clock_gap);
    let user = date + body_font().line_height + shell_px(s.lock_date_gap);
    let field = Rect {
        x: output.x + (output.width - width) / 2,
        y: user + body_font().line_height + shell_px(s.lock_user_gap),
        width,
        height: shell_px(s.lock_field_height),
    };
    let answer = field.bottom() + shell_px(s.lock_answer_gap);
    let messages = Rect {
        x: field.x,
        y: answer + body_font().line_height + LOCK_MESSAGE_GAP,
        width: field.width,
        height: LOCK_MESSAGE_ROWS * lock_message_row_height(),
    };
    // Share the account row so keyboard recovery never makes the password
    // prompt or its optional forecast need a taller display.
    let keyboard_width = field.width * 2 / 3;
    let keyboard = Rect {
        x: field.right() - keyboard_width,
        y: user - 2,
        width: keyboard_width,
        height: body_font().line_height + 4,
    };
    Some(LockLayout {
        keyboard,
        clock,
        date,
        user,
        field,
        answer,
        messages,
        // Under the messages, not under the answer line: PAM's own text is
        // part of the prompt and the card stands clear of all of it.
        forecast: shows_forecast.then(|| Rect {
            x: output.x + (output.width - lock_forecast_width()) / 2,
            y: messages.bottom() + lock_forecast_gap(),
            width: lock_forecast_width(),
            height: lock_forecast_height(),
        }),
    })
}

/// Where the Switch user button stands on the screen showing the prompt: at
/// its foot, apart from the prompt column so nothing in the column moves for
/// it, and not at all on a screen too short to hold both apart.
pub(super) fn lock_switch_user_button(output: Rect) -> Option<Rect> {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let layout = lock_layout(output)?;
    let column_bottom = layout
        .forecast
        .map_or(layout.messages.bottom(), |card| card.bottom());
    let s = shell_spacing();
    let margin = shell_px(s.lock_field_margin);
    let width = shell_px(s.lock_switch_user_width).min(output.width - margin * 2);
    let height = shell_px(s.lock_switch_user_height);
    let button = Rect {
        x: output.x + (output.width - width) / 2,
        y: output.bottom() - margin - height,
        width,
        height,
    };
    (width > 0 && button.y >= column_bottom + margin).then_some(button)
}

pub(super) fn lock_switch_user_button_at(state: &DesktopState) -> Option<Rect> {
    if !state.power.switch_user_available {
        return None;
    }
    let output = *state.outputs.get(lock_text_output(state)?)?;
    lock_switch_user_button(output)
}

pub(super) fn push_lock_switch_user(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    output: Rect,
    lock: Lock,
) {
    let Some(button) = lock_switch_user_button(output) else {
        return;
    };
    let settled = lock.switch_user_settle_micros == 0;
    skin::button(
        &mut ScenePainter::solids(elements, grid)
            .claiming(Claim::Ground)
            .edge_under_face(),
        &shell_theme(),
        area(button),
        &switch_user_look(),
        skin::State::REST.disabled(!settled),
    );
    let label = fitted_text(body_font(), "Switch user", (button.width - 8).max(0));
    push_button_label(
        elements,
        grid,
        &label,
        button,
        if settled {
            text_rgba()
        } else {
            lock_dim_text_rgba()
        },
    );
}

const LOCK_PICTURE_GAP: i32 = 6;

/// The square at the start of the account row the picture stands in: as
/// tall as the keyboard control sharing that row, so neither moves the field.
fn lock_account_picture_area(layout: &LockLayout) -> Rect {
    let edge = layout.keyboard.height;
    Rect {
        x: layout.field.x,
        y: layout.keyboard.y,
        width: edge,
        height: edge,
    }
}

pub(super) fn push_lock_account_picture(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    output: Rect,
) {
    let Some(layout) = lock_layout(output) else {
        return;
    };
    let account_width = layout.keyboard.x - layout.field.x - shell_metric(|s| s.lock_answer_gap);
    let picture = lock_account_picture_area(&layout);
    if account_width > (picture.width + LOCK_PICTURE_GAP) * 2 {
        push_account_picture(scene, grid, picture);
    }
}

pub(super) const LOCK_DRAW: WidgetSite = widget_site!(Draw);

pub(super) fn push_lock_prompt(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    output: Rect,
    lock: Lock,
    clock: Option<WallClockTime>,
    images: bool,
) {
    let Some(layout) = lock_layout(output) else {
        // lock_text_output selects a fitting curtain whenever one exists.
        // If none fits, the selected display still shows its curtain; a
        // lock screen that cannot draw its field is still a lock.
        return;
    };
    if let Some(time) = clock {
        push_centered_text(
            elements,
            grid,
            lock_clock_font(),
            &lock_clock_label(time),
            output,
            layout.clock,
            text_rgba(),
        );
        push_centered_text(
            elements,
            grid,
            body_font(),
            &lock_date_label(time),
            output,
            layout.date,
            lock_dim_text_rgba(),
        );
    }
    // Presentation only: the full name the account cache holds, or the login
    // name. Unlocking still answers for `session_user()`.
    let user = account_display_name();
    if !user.is_empty() {
        let mut account = Rect {
            x: layout.field.x,
            y: layout.user,
            width: layout.keyboard.x - layout.field.x - shell_metric(|s| s.lock_answer_gap),
            height: body_font().line_height,
        };
        let picture = lock_account_picture_area(&layout);
        let room = picture.width + LOCK_PICTURE_GAP;
        if account.width > room * 2 && account_picture_shown(grid, picture, images) {
            account.x += room;
            account.width -= room;
        }
        let user = fitted_text(body_font(), &user, account.width);
        push_centered_text(
            elements,
            grid,
            body_font(),
            &user,
            account,
            layout.user,
            lock_dim_text_rgba(),
        );
    }
    // Field border is the sole color signal on the prompt (green while checking, red when
    // refused/too long) so status is legible at a glance before reading the text below.
    let edge = match (lock.checking, lock.answer) {
        (Some(_), _) => seed_rgba(),
        (None, Some(LockAnswer::Refused | LockAnswer::TooLong)) => lock_refused_rgba(),
        (None, Some(_)) => lock_dim_text_rgba(),
        (None, None) => panel_edge_rgba(),
    };
    let theme = shell_theme();
    skin::lock_field(
        &mut ScenePainter::solids(elements, grid)
            .claiming(Claim::Ground)
            .edge_under_face(),
        &theme,
        area(layout.field),
        &lock_field_look(edge),
        skin::State::REST,
    );
    let text_look = lock_text_look();
    let visible = with_lock_conversation(|conversation| {
        conversation
            .prompt
            .as_ref()
            .is_some_and(|prompt| prompt.style == SessionPromptStyle::Visible)
    });
    if visible {
        LOCK_SECRET.with(|secret| {
            let secret = secret.borrow();
            let text = Rect {
                x: layout.field.x + 10,
                y: layout.field.y + lock_caret_inset(),
                width: (layout.field.width - 24).max(0),
                height: layout.field.height - 2 * lock_caret_inset(),
            };
            let geometry = ShellTextGeometry::sensitive(
                body_font(),
                secret.text(),
                seeddesk_ui::text_layout::Caret {
                    byte: secret.text().len(),
                    affinity: seeddesk_ui::text_layout::Affinity::Leading,
                },
                lock_secret_selected().then_some(0..secret.text().len()),
                text,
                Rect {
                    width: lock_caret_width(),
                    ..text
                },
            );
            for rectangle in &geometry.selection {
                skin::field::selection(
                    &mut ScenePainter::solids(elements, grid),
                    &theme,
                    area(*rectangle),
                    &text_look,
                );
            }
            geometry.paint(elements, grid, body_font(), text_rgba());
            if let Some(caret) = geometry.caret {
                skin::field::caret(
                    &mut ScenePainter::solids(elements, grid),
                    &theme,
                    area(caret),
                    &text_look,
                );
            }
        });
    } else {
        push_lock_field_content(elements, grid, layout.field, lock);
    }
    let (_, lines, count) = with_lock_conversation(|conversation| {
        pam_text_rows(
            &lock_screen_message_text(conversation, lock),
            layout.messages.width,
        )
    });
    let rows = LOCK_MESSAGE_ROWS as usize;
    let page = with_lock_conversation(|conversation| conversation.page)
        .min(count.saturating_sub(1) / rows);
    for (index, row) in lines
        .iter()
        .take(count)
        .skip(page * rows)
        .take(rows)
        .enumerate()
    {
        // Nothing the lock screen shows is shown text a person could copy.
        lay_text_line(
            elements,
            grid,
            detail_font(),
            &row.line,
            layout.messages.x,
            layout.messages.y + index as i32 * lock_message_row_height(),
            text_rgba(),
        );
    }
    let (answer, rgba) = lock_answer_line(lock, count > rows);
    push_centered_text(
        elements,
        grid,
        body_font(),
        &answer,
        output,
        layout.answer,
        rgba,
    );
}

#[cfg(test)]
pub(super) fn lock_message_lines(width: i32) -> Vec<String> {
    with_lock_conversation(|conversation| wrap_pam_text(&lock_message_text(conversation), width))
}

fn lock_screen_message_text(conversation: &LockConversation, lock: Lock) -> String {
    let mut text = lock_message_text(conversation);
    for line in lock_device_messages(lock) {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&line);
    }
    text
}

/// Collects conversation messages and prompts in order, omitting standard masked password prompts
/// (already represented by the field) while keeping hardware instructions, errors, and non-password
/// questions.
fn lock_message_text(conversation: &LockConversation) -> String {
    let mut lines = Vec::new();
    if let Some(prompt) = conversation
        .prompt
        .as_ref()
        .filter(|prompt| !prompt_names_the_field(prompt))
    {
        lines.push(prompt.text.as_str());
    }
    lines.extend(conversation.notes.iter().map(String::as_str));
    lines.join("\n")
}

/// Returns true only for masked prompts whose tail matches standard password/passphrase wording
/// (e.g. 'Password:', 'UNIX password:'), keeping echo-on prompts and specific token PIN questions
/// visible.
fn prompt_names_the_field(prompt: &SessionPrompt) -> bool {
    if prompt.style != SessionPromptStyle::Masked {
        return false;
    }
    let text = prompt
        .text
        .trim()
        .trim_end_matches(':')
        .trim()
        .to_lowercase();
    text.ends_with("password") || text.ends_with("passphrase")
}

/// Retain paragraph geometry for the pager, preserving its established tab
/// display and excluding the extra empty row after a final LF. Instructions
/// never contain the locally held response.
pub(super) fn pam_text_rows(text: &str, width: i32) -> (String, Arc<Vec<ShellTextRow>>, usize) {
    let display = text.replace('\t', " ");
    let rows = shell_text_rows(detail_font(), &display, width, usize::MAX);
    let count = rows
        .len()
        .saturating_sub(usize::from(display.ends_with('\n')));
    (display, rows, count)
}

/// Paging bounds the drawn subset without splitting original graphemes.
#[cfg(test)]
fn wrap_pam_text(text: &str, width: i32) -> Vec<String> {
    let (display, rows, count) = pam_text_rows(text, width);
    rows.iter()
        .take(count)
        .map(|row| display[row.source.clone()].to_owned())
        .collect()
}

/// Draws passphrase dots, Ctrl+A selection, and caret using only character count—never the
/// characters themselves—so broker scene state and screen captures cannot leak the passphrase.
pub(super) fn push_lock_field_content(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    field: Rect,
    lock: Lock,
) {
    let theme = shell_theme();
    let s = &theme.spacing.shell;
    let padding = shell_px(s.lock_field_padding);
    let dot_gap = shell_px(s.lock_dot_gap);
    let caret_width = shell_px(s.lock_caret_width);
    let caret_inset = shell_px(s.lock_caret_inset);
    let look = lock_text_look();
    let inside = field.width - padding * 2;
    let step = LOCK_DOT_SIZE + dot_gap;
    // Dots clamp at field width rather than scrolling so passphrase length past the edge is not
    // disclosed and typing never causes reflow.
    let room = usize::try_from(((inside - caret_width).max(0) / step).max(0)).unwrap_or(0);
    let drawn = lock.typed.min(room);
    let top = field.y + (field.height - LOCK_DOT_SIZE) / 2;
    if lock_secret_selected() && drawn > 0 {
        let selected_width = i32::try_from(drawn)
            .unwrap_or(i32::MAX / step)
            .saturating_mul(step)
            .saturating_sub(dot_gap);
        skin::field::selection(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(Rect {
                x: field.x + padding,
                y: field.y + caret_inset,
                width: selected_width,
                height: field.height - caret_inset * 2,
            }),
            &look,
        );
    }
    let text = theme.palette.shell.text.premultiplied();
    for index in 0..drawn {
        let offset = i32::try_from(index).unwrap_or(i32::MAX / step) * step;
        push_solid(
            elements,
            Rect {
                x: field.x + padding + offset,
                y: top,
                width: LOCK_DOT_SIZE,
                height: LOCK_DOT_SIZE,
            },
            text,
            false,
        );
    }
    // Show the caret even when empty to signal immediate typing readiness; hide it only while the
    // helper is checking an answer and keystrokes are ignored.
    if !lock_field_is_live(lock) {
        return;
    }
    let caret = i32::try_from(drawn).unwrap_or(i32::MAX / step) * step;
    skin::field::caret(
        &mut ScenePainter::solids(elements, grid),
        &theme,
        area(Rect {
            x: field.x + padding + caret,
            y: field.y + caret_inset,
            width: caret_width,
            height: field.height - caret_inset * 2,
        }),
        &look,
    );
}

/// Formats the single status line and color under the field, rounding wait countdowns up to whole
/// seconds so zero is never shown while still locked.
/// Shows the PgUp/PgDn hint only when PAM messages overflow the message block (`paged`).
pub(super) fn lock_answer_line(lock: Lock, paged: bool) -> (String, [u8; 4]) {
    let pager = if paged {
        ui_static(" · PgUp/PgDn reads more")
    } else {
        ""
    };
    if lock.checking.is_some() {
        return (
            with_lock_conversation(|conversation| {
                if conversation.prompt.is_some() || conversation.awaiting_first_question {
                    ui_format("Enter submits · Esc cancels{pager}", &[("pager", pager)])
                } else {
                    ui_format("Waiting… Esc cancels{pager}", &[("pager", pager)])
                }
            }),
            seed_rgba(),
        );
    }
    let seconds = lock.cooldown_micros.div_ceil(1_000_000);
    match lock.answer {
        Some(LockAnswer::Refused) if seconds > 0 => (
            ui_format(
                "Authentication failed. Try again in {seconds}s.",
                &[("seconds", &seconds.to_string())],
            ),
            lock_refused_rgba(),
        ),
        Some(LockAnswer::Refused) => (
            ui_static("Authentication failed. Try again.").to_owned(),
            lock_refused_rgba(),
        ),
        Some(LockAnswer::TooSoon) if seconds > 0 => (
            ui_format(
                "Wait {seconds}s before trying again.",
                &[("seconds", &seconds.to_string())],
            ),
            lock_refused_rgba(),
        ),
        Some(LockAnswer::TooSoon) => (
            ui_static("Type your password to try again.").to_owned(),
            lock_refused_rgba(),
        ),
        Some(LockAnswer::TooLong) => (
            ui_static("That is longer than a password can be.").to_owned(),
            lock_refused_rgba(),
        ),
        Some(LockAnswer::AccountRefused) => (
            ui_static("Account policy refused unlocking. Contact your administrator.").to_owned(),
            lock_refused_rgba(),
        ),
        Some(LockAnswer::TokenExpired) => (
            ui_static("Password expired. Change it from another session, then retry.").to_owned(),
            lock_refused_rgba(),
        ),
        Some(LockAnswer::AttemptsExceeded) => (
            ui_static("Too many attempts. Use another session or contact your administrator.")
                .to_owned(),
            lock_refused_rgba(),
        ),
        Some(LockAnswer::Cancelled) => (
            ui_static("Cancelled. Type your password to begin again.").to_owned(),
            lock_dim_text_rgba(),
        ),
        Some(LockAnswer::TimedOut) => (
            ui_static("Unlocking timed out. Type your password to try again.").to_owned(),
            lock_refused_rgba(),
        ),
        Some(LockAnswer::HelperFailed) => (
            ui_static(
                "Unlocking could not start or finish. Try again; Ctrl+Alt+F1 reaches a console.",
            )
            .to_owned(),
            lock_refused_rgba(),
        ),
        Some(LockAnswer::Unavailable) => (
            ui_static("Unlocking unavailable. Check the PAM setup; Ctrl+Alt+F1 reaches a console.")
                .to_owned(),
            lock_refused_rgba(),
        ),
        None if seconds > 0 => (
            ui_format(
                "Try again in {seconds}s.",
                &[("seconds", &seconds.to_string())],
            ),
            lock_dim_text_rgba(),
        ),
        None => (
            lock_device_invitation(lock)
                .unwrap_or_else(|| ui_static("Type your password and press Enter"))
                .to_owned(),
            lock_dim_text_rgba(),
        ),
    }
}

/// Omit seconds so the lock screen does not wake and repaint displays every second all night.
pub(super) fn lock_clock_label(time: WallClockTime) -> String {
    short_clock_label(time)
}

pub(super) fn lock_date_label(time: WallClockTime) -> String {
    short_date_label(time)
}

pub(super) fn push_centered_text(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    font: ShellFont,
    text: &str,
    area: Rect,
    y: i32,
    rgba: [u8; 4],
) {
    let width = text_width(font, text);
    if width > area.width || y < area.y || y + font.line_height > area.bottom() {
        return;
    }
    push_text(
        elements,
        grid,
        font,
        text,
        area.x + (area.width - width) / 2,
        y,
        rgba,
    );
}

pub(super) fn push_button_label(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    text: &str,
    area: Rect,
    rgba: [u8; 4],
) {
    let fitted = fitted_text(body_font(), text, (area.width - 4).max(1));
    push_centered_text(
        elements,
        grid,
        body_font(),
        &fitted,
        area,
        area.y + (area.height - body_font().line_height) / 2,
        rgba,
    );
}

pub(super) const SWITCHER_DRAW: WidgetSite = widget_site!(Draw);

/// Draws the Alt-Tab switcher: claims pointer input, keeps the active row highlight at every detail
/// level, and caches labels as images (see `SceneDetail::draws_labels_as_images`) so pointer motion
/// across rows does not repaint glyph runs.
pub(super) fn push_switcher(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    view: &SwitcherView,
    detail: SceneDetail,
) {
    let Some(layout) = switcher_layout(view.shell, view.slots.len(), view.index, view.first) else {
        return;
    };
    let theme = shell_theme();
    skin::popup(
        &mut ScenePainter::layers(scene, grid).claiming(Claim::Ground),
        &theme,
        area(layout.panel),
        &plate_look(
            switcher_rgba(),
            panel_edge_rgba(),
            Rounding::Large,
            Lift::Panel,
        ),
    );
    // Emit the selection plate before all rows so changing selection does not shift later rows in
    // the broker's positional diff.
    if let Some(row) = view
        .index
        .checked_sub(layout.first)
        .filter(|_| view.available.get(view.index).copied().unwrap_or(false))
        .and_then(|offset| layout.rows.get(offset))
    {
        skin::menu_item(
            &mut ScenePainter::solids(scene.solids, grid),
            &theme,
            area(row.row),
            &shell_look()
                .selected(ink(switcher_selected_rgba()))
                .corners(shell_corners(Rounding::Small)),
            skin::State::REST.selected(true),
        );
    }
    for (row, (slot, available)) in layout
        .rows
        .iter()
        .zip(view.slots.iter().zip(&view.available).skip(layout.first))
    {
        let from = scene.solids.len();
        let mut row_scene = SceneLayers {
            solids: &mut *scene.solids,
            rasters: &mut *scene.rasters,
            images: scene.images && *available,
        };
        if detail.draws_mark() {
            push_switcher_mark(&mut row_scene, grid, &slot.mark, row.icon);
        }
        if detail.draws_controls() {
            let title = fitted_text(body_font(), &slot.title, row.title.width);
            push_label(
                &mut row_scene,
                grid,
                body_font(),
                &title,
                row.title.x,
                row.title.y,
                text_rgba(),
            );
        }
        if !available {
            for element in &mut row_scene.solids[from..] {
                element.rgba = element.rgba.map(|channel| channel / 2);
            }
        }
    }
}

/// Draws the volume OSD without claiming pointer input so a 1.5s keyboard-triggered readout over
/// the screen never swallows clicks.
pub(super) fn push_volume_notice(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    output: ShellOutput,
    notice: VolumeNotice,
    controls: bool,
) {
    let Some(layout) = volume_notice_layout(output, notice) else {
        return;
    };
    // A muted machine keeps its reading and loses its colour: the bar still
    // says where the volume will come back to, in the grey of something that
    // is switched off.
    let filled = if notice.muted {
        volume_muted_rgba()
    } else {
        volume_fill_rgba()
    };
    let theme = shell_theme();
    skin::popup(
        &mut ScenePainter::layers(scene, grid),
        &theme,
        area(layout.panel),
        &notice_look(),
    );
    skin::progress(
        &mut ScenePainter::solids(scene.solids, grid),
        &theme,
        area(layout.track),
        layout.fill.width,
        &notice_level_look(filled),
    );
    if !controls {
        return;
    }
    let half = VOLUME_ICON_SIZE / 2;
    let icon_rgba = theme.palette.shell.text.premultiplied();
    push_status_mark_in(
        scene,
        grid,
        StatusMark::Speaker,
        layout.icon,
        half,
        icon_rgba,
    );
    let (sound, sound_rgba) = if notice.muted {
        (StatusMark::SpeakerMuted, volume_muted_rgba())
    } else {
        (StatusMark::SpeakerWaves, icon_rgba)
    };
    push_status_mark_in(scene, grid, sound, layout.icon, half, sound_rgba);
    let reading = format!("{}%", notice.percent);
    push_text(
        scene.solids,
        grid,
        body_font(),
        &reading,
        layout.value.right() - text_width(body_font(), &reading),
        layout.value.y,
        text_rgba(),
    );
}

/// Re-samples marks at switcher size rather than scaling chip runs, and emits app icons as single
/// cached images when allowed so pointer traversal across rows minimizes broker repaints.
pub(super) fn push_switcher_mark(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    mark: &WindowMark,
    box_rectangle: Rect,
) {
    if let Some(picture) = mark_picture(mark, mark_device_size(grid, box_rectangle)) {
        push_program_picture(scene, grid, box_rectangle, &picture);
        return;
    }
    let elements = &mut *scene.solids;
    let icon = match mark {
        WindowMark::Art(icon) => *icon,
        WindowMark::Picture(_) | WindowMark::Embedded { .. } | WindowMark::Owned { .. } => {
            WindowIcon::Plain
        }
    };
    match icon {
        // The Mutator wears the seed in the switcher.
        WindowIcon::Mutator => push_coverage_runs(
            elements,
            grid,
            &switcher_sprout_art(grid.scale_percent),
            box_rectangle,
            seed_rgba(),
        ),
        WindowIcon::Terminal => push_patch_mark(
            elements,
            grid,
            PatchMark::SwitcherTerminal,
            box_rectangle.x,
            box_rectangle.y,
            switcher_icon_rgba(),
        ),
        WindowIcon::Plain => push_patch_mark(
            elements,
            grid,
            PatchMark::SwitcherPlain,
            box_rectangle.x,
            box_rectangle.y,
            switcher_icon_rgba(),
        ),
    }
}

pub(super) fn clipped_scene_rectangle(
    rectangle: SceneRect,
    bounds: SceneRect,
) -> Option<SceneRect> {
    let left = i64::from(rectangle.x).max(i64::from(bounds.x));
    let top = i64::from(rectangle.y).max(i64::from(bounds.y));
    let right = rectangle.right().min(bounds.right());
    let bottom = rectangle.bottom().min(bounds.bottom());
    (left < right && top < bottom).then(|| SceneRect {
        x: i32::try_from(left).expect("clipped scene x fits i32"),
        y: i32::try_from(top).expect("clipped scene y fits i32"),
        width: i32::try_from(right - left).expect("clipped scene width fits i32"),
        height: i32::try_from(bottom - top).expect("clipped scene height fits i32"),
    })
}

/// Draws hardware key feedback notices; omits the level bar entirely when there is no level (e.g.
/// Caps Lock, pending mic) so an empty track is not misread as zero.
pub(super) fn push_feedback_notice(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    output: ShellOutput,
    notice: &FeedbackNotice,
    controls: bool,
) {
    let level = match &notice.kind {
        FeedbackKind::Brightness { percent } => Some(u32::from(*percent)),
        FeedbackKind::CapsLock { .. }
        | FeedbackKind::Microphone(_)
        | FeedbackKind::PictureText(_)
        | FeedbackKind::Dictation(_)
        | FeedbackKind::QuestionWaiting { .. } => None,
    };
    let label = feedback_notice_label(&notice.kind);
    // A waiting app's notice is a whole sentence with the app's name in it,
    // and a sentence cut off before the name says nothing.
    let layout = if matches!(notice.kind, FeedbackKind::QuestionWaiting { .. }) {
        text_notice_layout(output, text_width(body_font(), &label))
    } else {
        notice_layout(output, level.unwrap_or(0))
    };
    let Some(layout) = layout else {
        return;
    };
    if seeddesk_ui::appearance::TrustedSurface::active() {
        shown_text::record_dialog(layout.panel, scene.solids.len());
    }
    let theme = shell_theme();
    skin::popup(
        &mut ScenePainter::layers(scene, grid),
        &theme,
        area(layout.panel),
        &notice_look(),
    );
    if let Some(level) = level {
        skin::progress(
            &mut ScenePainter::solids(scene.solids, grid),
            &theme,
            area(layout.track),
            layout.fill.width,
            &notice_level_look(volume_fill_rgba()),
        );
        let _ = level;
    }
    if !controls {
        return;
    }
    push_feedback_mark(scene, grid, layout.icon, &notice.kind);
    let text = label;
    let right = layout.value.right();
    let left = if level.is_some() {
        layout.value.x
    } else {
        layout.icon.right() + volume_gap()
    };
    let text = fitted_text(body_font(), &text, (right - left).max(0));
    push_label(
        scene,
        grid,
        body_font(),
        &text,
        right - text_width(body_font(), &text),
        layout.value.y,
        text_rgba(),
    );
}

fn push_feedback_mark(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    icon: Rect,
    kind: &FeedbackKind,
) {
    let icon_rgba = text_rgba();
    match kind {
        FeedbackKind::Brightness { .. } => {
            push_patch_mark(
                scene.solids,
                grid,
                PatchMark::Brightness,
                icon.x,
                icon.y,
                icon_rgba,
            );
        }
        FeedbackKind::CapsLock { on } => {
            push_patch_mark(
                scene.solids,
                grid,
                PatchMark::CapsLock,
                icon.x,
                icon.y,
                if *on { icon_rgba } else { volume_muted_rgba() },
            );
        }
        FeedbackKind::PictureText(_) => {
            push_patch_mark(
                scene.solids,
                grid,
                PatchMark::Picture,
                icon.x,
                icon.y,
                volume_muted_rgba(),
            );
        }
        FeedbackKind::QuestionWaiting { .. } => {
            push_status_mark_in(
                scene,
                grid,
                StatusMark::Overflow,
                icon,
                VOLUME_ICON_SIZE / 2,
                icon_rgba,
            );
        }
        FeedbackKind::Microphone(notice) => {
            let muted = matches!(notice, MicrophoneNotice::Applied { muted: true, .. });
            let half = VOLUME_ICON_SIZE / 2;
            push_status_mark_in(
                scene,
                grid,
                StatusMark::Microphone,
                icon,
                half,
                if muted {
                    volume_muted_rgba()
                } else {
                    icon_rgba
                },
            );
            if muted {
                push_status_mark_in(
                    scene,
                    grid,
                    StatusMark::Cross,
                    icon,
                    half,
                    volume_muted_rgba(),
                );
            }
        }
        // The microphone in the recording colour while it is open, as the
        // bar's own microphone dot is; quiet once it has closed.
        FeedbackKind::Dictation(notice) => {
            push_status_mark_in(
                scene,
                grid,
                StatusMark::Microphone,
                icon,
                VOLUME_ICON_SIZE / 2,
                match notice {
                    DictationNotice::Listening => recording_rgba(),
                    DictationNotice::Writing | DictationNotice::LimitWriting => icon_rgba,
                    _ => volume_muted_rgba(),
                },
            );
        }
    }
}
