//! The shell's UI-thread half of AT-SPI. Bus threads never touch an app.
use super::{Application, Desk, PointerEvent, PointerEventKind, Shell, WindowId, BTN_LEFT};
use crate::accessibility::{Action, Session, Target, WindowSnapshot};
use crate::field_input::Host;

fn snapshot<A: Application>(
    app: &mut A,
    desk: &Desk<A>,
    window: WindowId,
) -> Option<WindowSnapshot> {
    snapshot_cached(app, desk, window, None, None)
}

fn snapshot_cached<A: Application>(
    app: &mut A,
    desk: &Desk<A>,
    window: WindowId,
    cached: Option<WindowSnapshot>,
    activation: Option<&crate::field::FieldActivation>,
) -> Option<WindowSnapshot> {
    let state = desk.state(window)?;
    let revision = state
        .commands
        .mode
        .is_none()
        .then(|| app.accessibility_controls_revision(window))
        .flatten();
    let mut snapshot = if let Some(mut cached) = cached.filter(|cached| {
        revision.is_some()
            && cached.controls_revision() == revision
            && cached.matches_window(
                window.serial(),
                &state.title,
                desk.keyboard_focus() == Some(window),
                state.size,
            )
    }) {
        cached.clear_owner_text();
        cached
    } else {
        let answer = seeddesk_app_ui::inventory::semantic(|| {
            crate::commands::inventory::for_window(
                app,
                desk,
                window,
                &state.commands,
                state.size,
                u32::MAX,
            )
        });
        WindowSnapshot::semantic(
            window.serial(),
            &state.title,
            desk.keyboard_focus() == Some(window),
            state.size,
            &answer,
        )
    };
    snapshot.set_controls_revision(revision);
    if state.commands.mode.is_some() {
        if let Some(view) = state.commands.text_field() {
            if !snapshot.owner_field(view.area, view.field, activation) {
                snapshot.field(view.area, view.field);
            }
        }
    } else {
        if let Some(view) = app.fields(window).text_field() {
            if !snapshot.owner_field(view.area, view.field, activation) {
                snapshot.field(view.area, view.field);
            }
        }
        app.accessibility_snapshot(desk, window, &mut snapshot);
    }
    Some(snapshot)
}

/// Describes every window's inventory to the AT-SPI session on the UI thread when access is enabled
/// and semantics changed; returns whether description ran (skipped for look-only
/// `Desk::damage_look`).
pub(super) fn refresh<A: Application>(shell: &mut Shell<A>, session: &Session) -> bool {
    // One wake may contain a retired activation followed by a fresh one.
    for _ in 0..2 {
        let Some(enabled) = session.enabled_changed() else {
            break;
        };
        shell.app.accessibility_enabled(enabled);
    }
    let windows = shell.desk.windows().collect::<Vec<_>>();
    let stamps = windows
        .iter()
        .filter_map(|window| {
            shell.desk.state(*window).map(|state| {
                (
                    window.serial(),
                    state.title.as_str(),
                    shell.desk.keyboard_focus() == Some(*window),
                    state.size,
                )
            })
        })
        .collect::<Vec<_>>();
    let dirty = windows.iter().any(|window| {
        shell
            .desk
            .state(*window)
            .is_some_and(|state| state.due.described())
    });
    if !session.needs_update(&stamps, dirty) {
        return false;
    }
    session.update(
        windows
            .iter()
            .filter_map(|window| {
                let mut snapshot = snapshot_cached(
                    &mut shell.app,
                    &shell.desk,
                    *window,
                    session.window_snapshot(window.serial()),
                    Some(session.field_activation()),
                )?;
                if let Some(state) = shell.desk.state(*window) {
                    if state.commands.mode.is_some() {
                        if let Some(view) = state.commands.text_field() {
                            for update in view.field.accessibility_updates() {
                                snapshot.text_update(update);
                            }
                        }
                    } else if let Some(view) = shell.app.fields(*window).text_field() {
                        for update in view.field.accessibility_updates() {
                            snapshot.text_update(update);
                        }
                    }
                }
                if shell
                    .desk
                    .state(*window)
                    .is_some_and(|state| state.commands.mode.is_none())
                {
                    for update in shell.app.accessibility_text_updates(*window) {
                        snapshot.text_update(update);
                    }
                }
                Some(snapshot)
            })
            .collect(),
    );
    for window in windows {
        if let Some(state) = shell.desk.state_mut(window) {
            state.due.settle_description();
        }
    }
    true
}

pub(super) fn dispatch<A: Application>(shell: &mut Shell<A>, session: &Session) {
    // At most 32 reads and 32 actions per turn, even under a bus flood.
    for _ in 0..32 {
        if let Some(request) = session.take_query() {
            let result = query_if(
                shell,
                &request.target,
                &request.query,
                session.window_snapshot(request.target.window),
                || request.valid(),
            );
            session.answer_query(request, result);
        }
        let Some(request) = session.take() else {
            continue;
        };
        let current = request.text_revision.is_none_or(|revision| {
            snapshot(
                &mut shell.app,
                &shell.desk,
                WindowId::from_serial(request.target.window),
            )
            .is_some_and(|snapshot| snapshot.confirms_text(&request.target, revision))
        });
        let accepted =
            current && act_if(shell, &request.target, &request.action, || request.valid());
        session.answer(request, accepted);
    }
}

fn query_if<A: Application>(
    shell: &mut Shell<A>,
    target: &Target,
    query: &crate::accessibility::TextQuery,
    cached: Option<WindowSnapshot>,
    valid: impl Fn() -> bool,
) -> Result<crate::accessibility::TextAnswer, crate::accessibility::TextError> {
    let window = WindowId::from_serial(target.window);
    if !valid()
        || !snapshot_cached(&mut shell.app, &shell.desk, window, cached, None)
            .is_some_and(|snapshot| snapshot.confirms_text(target, query.revision))
    {
        return Err(crate::accessibility::TextError::Stale);
    }
    let id = target
        .control_id
        .as_deref()
        .ok_or(crate::accessibility::TextError::Unavailable)?;
    if !valid() {
        return Err(crate::accessibility::TextError::Stale);
    }
    if let Some(state) = shell.desk.state(window) {
        if state.commands.mode.is_some() {
            if let Some(view) = state.commands.text_field() {
                if view.field.accessibility_id() == id {
                    return query_field(view.field, query);
                }
            }
            return Err(crate::accessibility::TextError::Unavailable);
        }
    }
    if let Some(view) = shell.app.fields(window).text_field() {
        if view.field.accessibility_id() == id && !view.field.accessibility_secret() {
            return query_field(view.field, query);
        }
    }
    shell.app.accessibility_text(&shell.desk, window, id, query)
}

fn query_field(
    field: &crate::field::Field,
    query: &crate::accessibility::TextQuery,
) -> Result<crate::accessibility::TextAnswer, crate::accessibility::TextError> {
    use crate::accessibility::{TextError, TextQueryKind};
    if field.accessibility_secret() {
        return Err(TextError::Secret);
    }
    // A multiline field can wrap. Logical newline boundaries are not its
    // visual lines; leave those queries unavailable until layout supplies them.
    if field.is_multiline()
        && matches!(
            query.kind,
            TextQueryKind::StringAtOffset {
                granularity: 3,
                legacy: false,
                ..
            } | TextQueryKind::StringAtOffset {
                granularity: 5 | 6,
                legacy: true,
                ..
            }
        )
    {
        return Err(TextError::Unavailable);
    }
    query.answer(field.content_token().1, field.text())
}

#[cfg(test)]
fn act<A: Application>(shell: &mut Shell<A>, target: &Target, action: &Action) -> bool {
    act_if(shell, target, action, || true)
}
pub(super) fn act_if<A: Application>(
    shell: &mut Shell<A>,
    target: &Target,
    action: &Action,
    valid: impl Fn() -> bool,
) -> bool {
    let window = WindowId::from_serial(target.window);
    snapshot(&mut shell.app, &shell.desk, window)
        .is_some_and(|snapshot| snapshot.confirms(target, action))
        && shell.accessible_action_if(window, target, action, valid)
}

impl<A: Application> Shell<A> {
    fn accessible_action_if(
        &mut self,
        window: WindowId,
        target: &Target,
        action: &Action,
        valid: impl Fn() -> bool,
    ) -> bool {
        if matches!(
            action,
            Action::Press | Action::Focus | Action::ShowContextMenu
        ) && (self.desk.press_serial.is_some() || self.desk.held_window().is_some())
        {
            return false;
        }
        let Some((x, y)) = target.point() else {
            return false;
        };
        let Some(state) = self.desk.state(window) else {
            return false;
        };
        let covered = state.commands.mode.is_some();
        let confirmed = {
            let answer = seeddesk_app_ui::inventory::semantic(|| {
                crate::commands::inventory::inspect_window(
                    &mut self.app,
                    &self.desk,
                    window,
                    &state.commands,
                    state.size,
                    x,
                    y,
                )
            });
            answer.is_some_and(|answer| target.confirms(&answer))
        };
        if !confirmed || !valid() {
            return false;
        }
        if !covered {
            if let Some(accepted) =
                self.app
                    .accessibility_action(&mut self.desk, window, target, action)
            {
                return accepted;
            }
        }
        if !valid() {
            return false;
        }
        match action {
            Action::Press | Action::Focus => {
                if *action == Action::Focus
                    && !matches!(
                        target.role.as_str(),
                        "text-field"
                            | "text_field"
                            | "field"
                            | "textbox"
                            | "password-field"
                            | "password"
                    )
                {
                    return false;
                }
                // This is an application action, not compositor input. In
                // particular it grants no serial for clipboard or activation.
                for kind in [
                    PointerEventKind::Motion { time: 0 },
                    PointerEventKind::Press {
                        time: 0,
                        button: BTN_LEFT,
                        serial: 0,
                    },
                    PointerEventKind::Release {
                        time: 0,
                        button: BTN_LEFT,
                        serial: 0,
                    },
                ] {
                    self.pointer_event(
                        window,
                        &PointerEvent {
                            position: (x, y),
                            kind,
                        },
                    );
                }
                self.desk.redraw(window);
                true
            }
            Action::ShowContextMenu => false,
            Action::Value(_) => false, // Requires the view model's semantic handler.
            Action::Caret(_)
            | Action::Selection(_, _)
            | Action::Replace(_)
            | Action::Insert(_, _)
            | Action::Delete(_, _) => {
                if covered {
                    let Some(state) = self.desk.state_mut(window) else {
                        return false;
                    };
                    let Some(view) = state.commands.text_field() else {
                        return false;
                    };
                    if !view.area.holds(x, y) {
                        return false;
                    }
                    let Some(field) = state.commands.text_field_mut() else {
                        return false;
                    };
                    if !valid() || !crate::accessibility::edit_field(field, action) {
                        return false;
                    }
                    state.commands.text_field_changed();
                    self.desk.redraw(window);
                    return true;
                }
                let mut fields = self.app.fields(window);
                let Some(view) = fields.text_field() else {
                    return false;
                };
                if view.field.is_sensitive() || !view.area.holds(x, y) {
                    return false;
                }
                let Some(field) = fields.text_field_mut() else {
                    return false;
                };
                if !valid() || !crate::accessibility::edit_field(field, action) {
                    return false;
                }
                if matches!(
                    action,
                    Action::Replace(_) | Action::Insert(_, _) | Action::Delete(_, _)
                ) {
                    fields.text_field_changed();
                }
                drop(fields);
                self.app.field_changed(&mut self.desk, window);
                self.desk.redraw(window);
                true
            }
        }
    }
}

#[cfg(test)]
#[path = "accessibility_tests.rs"]
mod tests;
