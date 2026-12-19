//! Transient composition for the generation's nonsensitive editable fields.
use super::*;
use seeddesk_core::desktop_protocol::DesktopTextInput;
use seeddesk_ui::composition::{
    self, Context as TextContext, CursorRectangle, Preedit, Purpose, Target, Transaction, Window,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Search(usize),
    Rename(u64),
    Launcher(u64),
}

#[derive(Clone, Copy)]
struct AppliedTransition {
    sequence: u64,
    origin: Target,
    current: Target,
}

#[derive(Clone)]
struct Active {
    field: Field,
    editor: Editor,
    input: DesktopTextInput,
    preedit: Option<Preedit>,
    retain_preedit: bool,
    force_publish: bool,
    transition: Option<AppliedTransition>,
}

#[derive(Default)]
struct Composition {
    next: u64,
    active: Option<Active>,
}

thread_local! {
    static COMPOSITION: RefCell<Composition> = RefCell::new(Composition::default());
}

fn field_source(state: &DesktopState) -> Option<(Field, Editor, usize, Purpose)> {
    if let Some((identity, editor, output, _)) = launcher_name_field(state) {
        return Some((Field::Launcher(identity), editor, output, Purpose::Normal));
    }
    if InteractionRoute::of(state).keyboard() != InteractionOwner::Shell {
        return None;
    }
    if time_settings_layout(state).is_some() || calendar_state(state).is_some() {
        return None;
    }
    if desktop_rename_has_keys(state) {
        let rename = desktop_rename()?;
        let field = desktop_rename_field(state)?;
        return Some((
            Field::Rename(rename.identity),
            rename.editor,
            field.output,
            Purpose::Normal,
        ));
    }
    let (index, _) = open_menu_output(state)?;
    let session = menu_session();
    // Do not claim input method for emoji search so the underlying window keeps focus to receive
    // the chosen emoji.
    if session.filter == MenuFilter::Emoji {
        return None;
    }
    Some((Field::Search(index), session.editor, index, Purpose::Search))
}

fn prepare_field(source: Option<&(Field, Editor, usize, Purpose)>) {
    COMPOSITION.with(|composition| {
        let mut composition = composition.borrow_mut();
        if let Some(active) = composition.active.as_mut() {
            if source.is_none_or(|(field, editor, _, _)| {
                active.field != *field || active.editor != *editor
            }) {
                active.preedit = None;
                active.retain_preedit = false;
                active.transition = None;
                clear_shell_preedit_layout();
            }
        } else {
            clear_shell_preedit_layout();
        }
    });
}

/// Retire composition against an ended field or changed committed source before
/// any geometry or painting can reuse its transient layout.
pub(super) fn prepare_shell_composition(state: &DesktopState) {
    prepare_field(field_source(state).as_ref());
}

fn field(state: &DesktopState) -> Option<(Field, Editor, usize, Rect, Purpose)> {
    let source = field_source(state);
    prepare_field(source.as_ref());
    let (field, editor, output, purpose) = source?;
    let cursor = match field {
        Field::Launcher(_) => launcher_name_geometry(&editor, launcher_name_field(state)?.3).anchor,
        Field::Rename(_) => desktop_rename_text_cursor(&editor, desktop_rename_field(state)?),
        Field::Search(_) => {
            let session = menu_session();
            let (_, items) = menu_list();
            let layout = menu_layout_of(*shell_outputs(state).get(output)?, &items, &session)?;
            menu_text_cursor(&layout, &editor)
        }
    };
    Some((field, editor, output, cursor, purpose))
}

/// Emit a context only on focus, content, selection or anchor changes. No preedit
/// enters the generation export, persistent state or committed editor.
pub(super) fn settle_shell_text_input(state: &DesktopState) -> DesktopAction {
    let current = field(state);
    COMPOSITION.with(|composition| {
        let mut composition = composition.borrow_mut();
        let Some((field, editor, output_index, cursor, purpose)) = current else {
            return if composition.active.take().is_some() {
                clear_shell_preedit_layout();
                DesktopAction::SetTextInput { context: None }
            } else {
                DesktopAction::None
            };
        };
        let output = state.outputs[output_index];
        let surrounding = Window::new(editor.text(), editor.caret(), editor.anchor())
            .ok()
            .map(|window| window.surrounding);
        let previous = composition
            .active
            .as_ref()
            .filter(|active| active.field == field);
        let (target, preedit) = if let Some(previous) = previous {
            let changed = previous.editor != editor;
            (
                Target {
                    revision: previous
                        .input
                        .context
                        .target
                        .revision
                        .checked_add(u64::from(changed))
                        .expect("text revision exhausted"),
                    ..previous.input.context.target
                },
                if changed && !previous.retain_preedit {
                    None
                } else {
                    previous.preedit.clone()
                },
            )
        } else {
            clear_shell_preedit_layout();
            composition.next = composition
                .next
                .checked_add(1)
                .filter(|next| *next <= u64::from(u32::MAX))
                .expect("text identity exhausted");
            (
                Target {
                    // A candidate and the active worker coexist during restore.
                    // Their process identities keep delayed old-worker events from
                    // matching a successor's first editable lifetime.
                    identity: (u64::from(std::process::id()) << 32) | composition.next,
                    revision: 1,
                },
                None,
            )
        };
        let x = (cursor.x - output.x).clamp(0, output.width.saturating_sub(cursor.width));
        let y = (cursor.y - output.y).clamp(0, output.height.saturating_sub(cursor.height));
        let input = DesktopTextInput {
            output: output_index,
            context: TextContext {
                target,
                purpose,
                sensitive: false,
                cursor_rectangle: CursorRectangle {
                    x,
                    y,
                    width: cursor.width.min(output.width),
                    height: cursor.height.min(output.height),
                },
                surrounding,
            },
        };
        let changed = composition
            .active
            .as_ref()
            .is_none_or(|previous| previous.input != input || previous.force_publish);
        let transition = composition
            .active
            .as_ref()
            .filter(|previous| {
                previous.field == field
                    && previous.editor == editor
                    && previous.input.context.target == input.context.target
            })
            .and_then(|previous| previous.transition);
        composition.active = Some(Active {
            transition,
            field,
            editor,
            input: input.clone(),
            preedit,
            retain_preedit: false,
            force_publish: false,
        });
        if changed {
            DesktopAction::SetTextInput {
                context: Some(input),
            }
        } else {
            DesktopAction::None
        }
    })
}

pub(super) fn shell_text_input_context() -> Option<DesktopTextInput> {
    COMPOSITION.with(|composition| {
        composition
            .borrow()
            .active
            .as_ref()
            .map(|active| active.input.clone())
    })
}

/// The current nonsensitive editor lifetime, checked against its actual source.
/// Secret fields never participate in this adapter.
pub(super) fn shell_text_input_target(state: &DesktopState) -> Option<Target> {
    let (field, editor, _, _) = field_source(state)?;
    COMPOSITION.with(|composition| {
        composition
            .borrow()
            .active
            .as_ref()
            .filter(|active| active.field == field && active.editor == editor)
            .map(|active| active.input.context.target)
    })
}

/// Commit a complete local string to the real editor. Validate the whole value
/// and reserve its final size before removing any selected bytes. This is a
/// local edit, with no engine transaction or causal acknowledgement.
pub(super) fn insert_shell_text(
    state: &mut DesktopState,
    target: Target,
    text: &str,
) -> Option<DesktopAction> {
    let (field, editor, _, _) = field_source(state)?;
    if shell_text_input_target(state) != Some(target)
        || text.chars().any(char::is_control)
        || (matches!(field, Field::Rename(_)) && text.contains('/'))
        || (matches!(field, Field::Search(_)) && text.chars().count() > menu_query_room(&editor))
        || (matches!(field, Field::Launcher(_))
            && editor.text().len() - editor.selection().map_or(0, |range| range.len()) + text.len()
                > crate::dynamic_launcher::authority::MAX_NAME_BYTES)
    {
        return None;
    }
    let mut applied = false;
    let apply = |editor: &mut Editor| applied = editor.try_insert_str(text).is_ok();
    match field {
        Field::Search(_) => update_menu_query(apply),
        Field::Rename(_) => update_desktop_rename(apply),
        Field::Launcher(_) => update_launcher_name(apply),
    }
    if !applied {
        return None;
    }
    // End external preedit and its causal proof even when the insertion has
    // the same visible bytes. Publishing refreshes the true source/selection.
    cancel_shell_composition();
    Some(settle_shell_text_input(state))
}

/// A local editing gesture ends composition even when its caret does not move.
pub(super) fn cancel_shell_composition() {
    if let Some(context) = shell_text_input_context() {
        reset_shell_composition(context.context.target);
    }
}

pub(super) fn reset_shell_composition(target: Target) {
    reset_shell_transaction(target, None);
}

pub(super) fn reset_shell_transaction(target: Target, after_transaction: Option<u64>) {
    COMPOSITION.with(|composition| {
        if let Some(active) = composition.borrow_mut().active.as_mut().filter(|active| {
            active.input.context.target == target
                || active.transition.is_some_and(|proof| {
                    Some(proof.sequence) == after_transaction
                        && proof.origin == target
                        && proof.current == active.input.context.target
                })
        }) {
            clear_shell_preedit_layout();
            active.preedit = None;
            active.transition = None;
            active.force_publish = true;
            active.input.context.target.revision = active
                .input
                .context
                .target
                .revision
                .checked_add(1)
                .expect("text revision exhausted");
        }
    });
}

#[cfg(test)]
pub(super) fn apply_shell_composition(state: &DesktopState, transaction: Transaction) {
    apply_shell_transaction(state, transaction, 1);
}

pub(super) fn apply_shell_transaction(
    state: &DesktopState,
    transaction: Transaction,
    sequence: u64,
) {
    if sequence == 0 {
        return;
    }
    let Some((field, editor, _, _, _)) = field(state) else {
        return;
    };
    COMPOSITION.with(|composition| {
        let mut composition = composition.borrow_mut();
        let Some(active) = composition
            .active
            .as_mut()
            .filter(|active| active.field == field && active.editor == editor)
        else {
            return;
        };
        let Ok(plan) = composition::apply(
            editor.text(),
            editor.caret(),
            editor.anchor(),
            &active.input.context,
            &transaction,
        ) else {
            return;
        };
        // These are single-line fields; refuse a complete batch instead of
        // rewriting its bytes. The Start limit is its existing field policy.
        let mut count = editor.text().chars().count();
        let mut bytes = editor.text().len();
        for replacement in &plan.replacements {
            if replacement.text.chars().any(char::is_control)
                || (matches!(field, Field::Rename(_)) && replacement.text.contains('/'))
            {
                return;
            }
            bytes = bytes - replacement.range.len() + replacement.text.len();
            count = count - editor.text()[replacement.range.clone()].chars().count()
                + replacement.text.chars().count();
        }
        if (matches!(field, Field::Search(_)) && count > MAX_MENU_QUERY)
            || (matches!(field, Field::Launcher(_))
                && bytes > crate::dynamic_launcher::authority::MAX_NAME_BYTES)
        {
            return;
        }
        if !plan.replacements.is_empty()
            || plan.cursor != editor.caret()
            || plan.anchor != editor.anchor()
        {
            let mut applied = false;
            let apply = |editor: &mut Editor| {
                // The shared helper already validated this exact editor snapshot.
                // Reservation failure leaves its committed bytes unchanged.
                applied = editor.try_apply_composition(&plan).is_ok();
                if applied {
                    active.editor = editor.clone();
                }
            };
            match field {
                Field::Search(_) => update_menu_query(apply),
                Field::Rename(_) => update_desktop_rename(apply),
                Field::Launcher(_) => update_launcher_name(apply),
            }
            if !applied {
                return;
            }
            clear_shell_preedit_layout();
            active.input.context.target.revision = active
                .input
                .context
                .target
                .revision
                .checked_add(1)
                .expect("text revision exhausted");
            active.force_publish = true;
        }
        if active.preedit.as_ref().map(|preedit| preedit.text.as_str())
            != plan.preedit.as_ref().map(|preedit| preedit.text.as_str())
        {
            clear_shell_preedit_layout();
        }
        active.preedit = plan.preedit;
        active.retain_preedit = true;
        active.transition = Some(AppliedTransition {
            sequence,
            origin: transaction.target,
            current: active.input.context.target,
        });
    });
}

/// The engine sees ordinary field keys; shortcuts still run in the generation.
/// Reinjected keys reach the field handler directly.
pub(super) fn shell_engine_takes_key(state: &DesktopState, key: &KeyPress) -> bool {
    !key.broker_owned
        && !key.modifiers.ctrl
        && !key.modifiers.alt
        && !key.modifiers.logo
        && chosen_input_method(state).is_some_and(|choice| choice.active)
        && state.keyboard.input_method.connected
        && state.keyboard.input_method.grabbed
        && field(state).is_some()
        && (shell_preedit().is_some()
            || key.text.is_some()
            || matches!(
                key.evdev_code,
                BACKSPACE_EVDEV_CODE
                    | DELETE_EVDEV_CODE
                    | LEFT_EVDEV_CODE
                    | RIGHT_EVDEV_CODE
                    | HOME_EVDEV_CODE
                    | END_EVDEV_CODE
            ))
}

pub(super) fn shell_reinjected_key(
    state: &mut DesktopState,
    target: Target,
    key: KeyPress,
    after_transaction: Option<u64>,
) -> DesktopAction {
    let Some((field, editor, _, _, _)) = field(state) else {
        return DesktopAction::None;
    };
    let (valid, transition) = COMPOSITION.with(|composition| {
        let composition = composition.borrow();
        let Some(active) = composition
            .active
            .as_ref()
            .filter(|active| active.field == field && active.editor == editor)
        else {
            return (false, None);
        };
        let transition = active.transition.filter(|proof| {
            Some(proof.sequence) == after_transaction
                && proof.origin == target
                && proof.current == active.input.context.target
        });
        (
            active.input.context.target == target || transition.is_some(),
            transition,
        )
    });
    if !valid || key.state != ShortcutKeyState::Pressed {
        return DesktopAction::None;
    }
    // The engine follows the grab's repeat schedule and reinjects repeats.
    // Calling the outer physical-key dispatcher would arm a second repeat and
    // let an old-revision release leave it running after this edit.
    let action = if desktop_rename_has_keys(state) {
        handle_desktop_rename_key(state, key)
    } else {
        handle_start_menu_key(state, key)
    }
    .map_or(DesktopAction::None, |(action, _)| action);
    let context = settle_shell_text_input(state);
    // Only this explicitly attested chain may follow an edit made by an
    // earlier queued batch. Local cancellation cleared its proof above.
    if let Some(proof) = transition {
        COMPOSITION.with(|composition| {
            if let Some(active) = composition
                .borrow_mut()
                .active
                .as_mut()
                .filter(|active| active.field == field)
            {
                active.transition = Some(AppliedTransition {
                    current: active.input.context.target,
                    ..proof
                });
            }
        });
    }
    desktop_actions([action, context])
}

/// Preedit may be painted only against the source and selection it belongs to.
pub(super) fn menu_preedit_for(editor: &Editor) -> Option<Preedit> {
    menu_preedit_target_for(editor)?;
    COMPOSITION.with(|composition| {
        composition
            .borrow()
            .active
            .as_ref()
            .filter(|active| matches!(active.field, Field::Search(_)) && &active.editor == editor)
            .and_then(|active| active.preedit.clone())
    })
}

pub(super) fn desktop_rename_preedit_for(editor: &Editor) -> Option<Preedit> {
    desktop_rename_preedit_target_for(editor)?;
    let identity = desktop_rename()?.identity;
    COMPOSITION.with(|composition| {
        composition
            .borrow()
            .active
            .as_ref()
            .filter(|active| active.field == Field::Rename(identity) && &active.editor == editor)
            .and_then(|active| active.preedit.clone())
    })
}

pub(super) fn menu_preedit_target_for(editor: &Editor) -> Option<Target> {
    COMPOSITION.with(|composition| {
        composition
            .borrow()
            .active
            .as_ref()
            .filter(|active| matches!(active.field, Field::Search(_)) && &active.editor == editor)
            .filter(|active| active.preedit.is_some())
            .map(|active| active.input.context.target)
    })
}

pub(super) fn desktop_rename_preedit_target_for(editor: &Editor) -> Option<Target> {
    let identity = desktop_rename()?.identity;
    COMPOSITION.with(|composition| {
        composition
            .borrow()
            .active
            .as_ref()
            .filter(|active| active.field == Field::Rename(identity) && &active.editor == editor)
            .filter(|active| active.preedit.is_some())
            .map(|active| active.input.context.target)
    })
}

pub(super) fn launcher_name_preedit_for(editor: &Editor) -> Option<Preedit> {
    let identity = launcher_name_editor()?.0;
    COMPOSITION.with(|composition| {
        composition
            .borrow()
            .active
            .as_ref()
            .filter(|active| active.field == Field::Launcher(identity) && &active.editor == editor)
            .and_then(|active| active.preedit.clone())
    })
}
pub(super) fn launcher_name_preedit_target_for(editor: &Editor) -> Option<Target> {
    let identity = launcher_name_editor()?.0;
    COMPOSITION.with(|composition| {
        composition
            .borrow()
            .active
            .as_ref()
            .filter(|active| {
                active.field == Field::Launcher(identity)
                    && &active.editor == editor
                    && active.preedit.is_some()
            })
            .map(|active| active.input.context.target)
    })
}

pub(super) fn menu_preedit() -> Option<Preedit> {
    menu_preedit_for(&menu_session().editor)
}

pub(super) fn desktop_rename_preedit() -> Option<Preedit> {
    desktop_rename_preedit_for(&desktop_rename()?.editor)
}

pub(super) fn shell_preedit() -> Option<Preedit> {
    menu_preedit()
        .or_else(desktop_rename_preedit)
        .or_else(|| launcher_name_preedit_for(&launcher_name_editor()?.1))
}

/// Publication follows adoption. Keep identity allocation monotonic even when
/// the context a proposal declared is discarded.
pub(super) struct PublicationCheckpoint(Option<Active>);
pub(super) fn publication_checkpoint() -> PublicationCheckpoint {
    PublicationCheckpoint(COMPOSITION.with(|composition| composition.borrow().active.clone()))
}
pub(super) fn restore_publication(checkpoint: PublicationCheckpoint) {
    COMPOSITION.with(|composition| composition.borrow_mut().active = checkpoint.0);
    clear_shell_preedit_layout();
}
