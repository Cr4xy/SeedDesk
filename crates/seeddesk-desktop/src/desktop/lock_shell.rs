use super::*;
use seeddesk_session_policy::secret_text::SecretText;

// The lock screen holds all keyboard and pointer input on the exclusive plane so clients receive
// nothing; only a broker-supervised PAM transaction for the session account unlocks it.

thread_local! {
    static LOCK_OBSERVATION: RefCell<LockObservation> = RefCell::new(LockObservation::default());
    static LOCK_CONVERSATION: RefCell<LockConversation> = RefCell::new(LockConversation::default());
    /// Process-local passphrase buffer kept outside GenerationState so it is never serialized to
    /// broker replies or migrated across reloads; a replacement generation always starts empty.
    pub(super) static LOCK_SECRET: RefCell<LockSecret> = const {
        RefCell::new(LockSecret {
            value: None,
            selected: false,
        })
    };
}

// Process-local ownership and action completion; not migrated across generation reloads, though
// accepted completion remains observable until another curtain replaces its scope.
struct LockObservation {
    scope: String,
    reset_sequence: u64,
    submitted: Option<(u64, u64)>,
    completion: Option<WidgetAuthenticationCompletion>,
}

impl Default for LockObservation {
    fn default() -> Self {
        Self {
            scope: uuid::Uuid::new_v4().simple().to_string(),
            reset_sequence: 0,
            submitted: None,
            completion: None,
        }
    }
}

fn observe_explicit_lock_reset() {
    LOCK_OBSERVATION.with(|value| {
        let mut value = value.borrow_mut();
        if let Some(next) = value.reset_sequence.checked_add(1) {
            value.reset_sequence = next;
        } else {
            // An exhausted identity cannot authorize a repeated action.
            *value = LockObservation::default();
        }
    });
}

pub(super) fn lock_authentication_observation(state: &DesktopState) -> WidgetAuthentication {
    let lock = generation_state(state).lock;
    let prompt = with_lock_conversation(|conversation| {
        conversation
            .prompt
            .as_ref()
            .map(|prompt| WidgetAuthenticationPrompt {
                serial: prompt.serial,
                masked: prompt.style == SessionPromptStyle::Masked,
            })
    });
    let owner = InteractionRoute::of(state).keyboard() == InteractionOwner::Lock;
    LOCK_OBSERVATION.with(|value| {
        let value = value.borrow();
        WidgetAuthentication {
            scope: value.scope.clone(),
            phase: match lock {
                None => WidgetAuthenticationPhase::Inactive,
                Some(lock) if lock.checking.is_none() => WidgetAuthenticationPhase::Idle,
                Some(_) if prompt.is_some() => WidgetAuthenticationPhase::Prompt,
                Some(_) => WidgetAuthenticationPhase::Waiting,
            },
            reset_sequence: value.reset_sequence,
            attempt: lock.and_then(|lock| lock.checking),
            prompt: lock.and_then(|lock| lock.checking).and(prompt),
            input_ready: owner && lock.is_some_and(lock_field_is_live),
            can_begin: owner
                && lock.is_some_and(|lock| lock.checking.is_none() && lock.cooldown_micros == 0),
            completion: value.completion,
        }
    })
}

/// Process-local PAM conversation state kept outside GenerationState so prompts, instructions, and
/// responses are never serialized, migrated, or exposed to UI inspection (transactions die with the
/// process).
#[derive(Default)]
pub(super) struct LockConversation {
    /// The question awaiting an answer, if the module is waiting for one. An
    /// informational or error message is never one of these: it is answered
    /// the moment it arrives and kept in `notes` to be read.
    pub(super) prompt: Option<SessionPrompt>,
    /// All informational and error messages for this attempt in order; retained rather than
    /// overwritten so sequential module instructions (e.g. hardware prompts) are not lost before
    /// being read.
    pub(super) notes: Vec<String>,
    /// The serial of the last message received, which the next one has to
    /// follow exactly. A gap or a repeat means the wire is not the
    /// conversation this screen thinks it is holding, and the attempt ends.
    pub(super) serial: u64,
    /// Which page of that text is being shown, walked with PgUp and PgDn.
    pub(super) page: usize,
    /// True while awaiting the attempt's first prompt so characters typed to start the attempt
    /// survive into the first masked question; subsequent questions always start with an empty
    /// field.
    pub(super) awaiting_first_question: bool,
    /// Records Enter pressed while awaiting the first prompt so a fast type-and-submit is applied
    /// once the question arrives instead of being lost.
    submit_when_asked: bool,
}
pub(super) fn with_lock_conversation<R>(read: impl FnOnce(&LockConversation) -> R) -> R {
    LOCK_CONVERSATION.with(|value| read(&value.borrow()))
}
pub(super) fn clear_lock_conversation() {
    clear_lock_secret();
    reset_lock_conversation();
}
/// Clears the conversation without emptying the secret field, because typing into an idle screen
/// starts a new attempt whose opening characters belong to its first answer. Full clears use
/// clear_lock_conversation.
fn reset_lock_conversation() {
    LOCK_CONVERSATION.with(|value| *value.borrow_mut() = LockConversation::default());
}
pub(super) fn receive_lock_prompt(
    state: &mut DesktopState,
    attempt: u64,
    prompt: SessionPrompt,
) -> DesktopAction {
    if let Some(action) = receive_device_prompt(state, attempt, &prompt) {
        return action;
    }
    if !generation_state(state)
        .lock
        .is_some_and(|lock| lock.checking == Some(attempt))
    {
        return DesktopAction::None;
    }
    if !prompt.valid()
        || !with_lock_conversation(|conversation| prompt.serial == conversation.serial + 1)
    {
        return cancel_lock_attempt(state);
    }
    let serial = prompt.serial;
    let informational = matches!(
        prompt.style,
        SessionPromptStyle::Information | SessionPromptStyle::Error
    );
    // Pre-typed characters survive only the first masked question of an attempt: echo-on prompts
    // never inherit secrets onto the screen, second questions start fresh, and informational
    // messages leave the field untouched.
    let (continues_the_field, waiting_enter) = with_lock_conversation(|conversation| {
        (
            conversation.awaiting_first_question && prompt.style == SessionPromptStyle::Masked,
            conversation.submit_when_asked,
        )
    });
    if !informational && !continues_the_field {
        clear_lock_secret();
    }
    LOCK_CONVERSATION.with(|value| {
        let mut value = value.borrow_mut();
        // Retain every bounded informational/error message for this attempt:
        // multi-message callbacks must not erase an unread hardware instruction.
        value.serial = serial;
        if informational {
            value.notes.push(prompt.text.clone());
        } else {
            // A message that asks nothing leaves a held Enter held: it is owed
            // to the first real question, which this attempt has still not
            // asked. A question spends it.
            value.awaiting_first_question = false;
            value.submit_when_asked = false;
        }
        value.prompt = (!informational).then_some(prompt);
        value.page = 0;
    });
    if informational {
        DesktopAction::RespondSession {
            attempt,
            prompt: serial,
            response: SessionResponse::empty(),
        }
    } else if continues_the_field && waiting_enter {
        offer_lock_passphrase(state)
    } else {
        DesktopAction::None
    }
}
/// Abandons any active attempt and clears the field/notes while staying locked. Safe when idle:
/// only notifies the broker and reports cancellation if an attempt existed, so Escape after a
/// refusal keeps the refusal visible.
pub(super) fn cancel_lock_attempt(state: &mut DesktopState) -> DesktopAction {
    let attempt = generation_state(state).lock.and_then(|lock| lock.checking);
    clear_lock_conversation();
    update_generation_state(state, |generation| {
        if let Some(lock) = generation.lock.as_mut() {
            lock.checking = None;
            lock.typed = 0;
            if attempt.is_some() {
                lock.answer = Some(LockAnswer::Cancelled);
            }
        }
    });
    attempt.map_or(DesktopAction::None, |attempt| {
        DesktopAction::CancelSessionAuthentication { attempt }
    })
}

/// Process-private secret and whole-field Ctrl+A selection (single end-of-text caret, kept out of
/// migrated state). Stored in a core-dump-excluded page mapped at generation start, zeroed on
/// clear, and kept for process life.
pub(super) struct LockSecret {
    value: Option<SecretText>,
    selected: bool,
}

impl LockSecret {
    pub(super) fn text(&self) -> &str {
        self.value.as_ref().map_or("", SecretText::as_str)
    }

    /// The field's page, mapped here if generation start did not map it. Only
    /// tests start without generation start; `None` when it cannot be mapped,
    /// and the field then takes no characters.
    fn page(&mut self) -> Option<&mut SecretText> {
        if self.value.is_none() {
            self.value = SecretText::new().ok();
        }
        self.value.as_mut()
    }

    fn clear(&mut self) {
        if let Some(value) = self.value.as_mut() {
            value.clear();
        }
        self.selected = false;
    }
}

/// Maps the pages of both password fields this generation draws, the lock
/// screen's and the administrator prompt's, before either can be typed into.
pub(super) fn prepare_password_fields() -> io::Result<()> {
    LOCK_SECRET.with(|secret| {
        let mut secret = secret.borrow_mut();
        if secret.value.is_none() {
            secret.value = Some(SecretText::new()?);
        }
        io::Result::Ok(())
    })?;
    crate::polkit::prepare_secret_field()
}

pub(super) fn lock_secret_length() -> usize {
    LOCK_SECRET.with(|secret| secret.borrow().text().chars().count())
}

pub(super) fn lock_secret_selected() -> bool {
    LOCK_SECRET.with(|secret| secret.borrow().selected)
}

pub(super) fn select_lock_secret() -> usize {
    LOCK_SECRET.with(|secret| {
        let mut secret = secret.borrow_mut();
        let selected = !secret.text().is_empty();
        if secret.selected != selected {
            retire_local_secret_editor();
        }
        secret.selected = selected;
        secret.text().chars().count()
    })
}

/// Appends one typed character, unless the field is already as long as a
/// passphrase may be. Typing replaces a whole-field selection. Answers the
/// length that leaves.
pub(super) fn push_lock_secret(character: char) -> usize {
    LOCK_SECRET.with(|secret| {
        let mut secret = secret.borrow_mut();
        if secret.selected {
            secret.clear();
        }
        if let Some(value) = secret.page() {
            value.push(character);
        }
        secret.text().chars().count()
    })
}

/// Insert one trusted local composition atomically. Invalid/oversized text
/// changes neither the selected secret nor the active PAM conversation.
pub(super) fn insert_lock_text(state: &mut DesktopState, text: &str) -> DesktopAction {
    if InteractionRoute::of(state).keyboard() != InteractionOwner::Lock
        || !generation_state(state).lock.is_some_and(lock_field_is_live)
        || text.is_empty()
        || text.chars().any(char::is_control)
    {
        return DesktopAction::None;
    }
    let inserted = LOCK_SECRET.with(|secret| {
        let mut secret = secret.borrow_mut();
        let selected = secret.selected;
        let value = secret.page()?;
        let before = if selected { 0 } else { value.len() };
        if before.saturating_add(text.len()) > MAX_SESSION_SECRET_BYTES {
            return None;
        }
        if selected {
            value.clear();
        }
        value.push_str(text);
        let typed = value.char_count();
        secret.selected = false;
        Some(typed)
    });
    let Some(typed) = inserted else {
        return DesktopAction::None;
    };
    update_generation_state(state, |generation| {
        if let Some(lock) = generation.lock.as_mut() {
            lock.typed = typed;
        }
    });
    begin_lock_attempt_if_idle(state)
}

pub(super) fn pop_lock_secret() -> usize {
    LOCK_SECRET.with(|secret| {
        let mut secret = secret.borrow_mut();
        if !secret.text().is_empty() && virtual_key_source().is_none() {
            retire_local_secret_editor();
        }
        if secret.selected {
            secret.clear();
        } else if let Some(value) = secret.value.as_mut() {
            value.pop();
        }
        secret.text().chars().count()
    })
}

pub(super) fn clear_lock_secret() {
    retire_local_secret_editor();
    set_held_key(None);
    LOCK_SECRET.with(|secret| secret.borrow_mut().clear());
}

/// Moves the secret into a fresh core-dump-excluded page as a one-shot SessionResponse and always
/// clears the field; fails only if page allocation fails, leaving the typed secret in the field.
pub(super) fn take_lock_secret() -> std::io::Result<SessionResponse> {
    retire_local_secret_editor();
    LOCK_SECRET.with(|secret| {
        let mut secret = secret.borrow_mut();
        let taken = SessionResponse::copy_of(secret.text());
        secret.clear();
        taken
    })
}

/// Cancels the attempt rather than sending a passphrase from ordinary memory when a secret page
/// cannot be mapped, matching the admin prompt and logging only the errno.
pub(super) fn answer_unavailable(
    state: &mut DesktopState,
    error: &std::io::Error,
) -> DesktopAction {
    eprintln!(
        "lock_answer_unavailable errno={}",
        error.raw_os_error().unwrap_or(0)
    );
    cancel_lock_attempt(state)
}

/// Whether a key is being pressed on its own rather than as somebody's
/// shortcut. A Shift makes no difference to any of the keys this asks about.
pub(super) const fn modifiers_are_bare(modifiers: ShortcutModifiers) -> bool {
    !modifiers.ctrl && !modifiers.alt && !modifiers.logo
}

pub(super) fn lock_after_micros(state: &DesktopState) -> Option<u64> {
    let seconds = persistent_state(state).lock_after_seconds.0;
    (seconds != 0).then(|| seconds.saturating_mul(MICROS_PER_SECOND))
}

/// Records how long the desktop waits without input before it locks, and starts that wait anew.
pub(super) fn choose_lock_after(state: &mut DesktopState, seconds: u64) {
    update_persistent_state(state, |persistent| {
        persistent.lock_after_seconds = LockAfterSeconds(seconds);
    });
    restart_idle_lock_interval(state);
}

pub(super) fn automatic_idle_inhibited(state: &DesktopState) -> bool {
    state.power.idle_inhibited
        || !state.idle_inhibitors.is_empty()
        || state.application_session_control.capacity_exhausted
        || state
            .application_session_control
            .inhibitors
            .iter()
            .any(|inhibitor| inhibitor.flags & INHIBIT_IDLE != 0)
        || generation_state(state).recording.is_some()
}

/// Starts a full idle-lock interval from now in the broker's idle-age coordinates, giving unlock or
/// final inhibitor release a full grace period even if physical input happened earlier.
pub(super) fn restart_idle_lock_interval(state: &mut DesktopState) {
    let Some(interval) = lock_after_micros(state) else {
        return;
    };
    let activity = state.activity;
    let inhibited = automatic_idle_inhibited(state);
    update_generation_state(state, |generation| {
        generation.idle_lock = IdleLock {
            initialized: true,
            activity_serial: activity.serial,
            deadline_idle_micros: activity.idle_micros.saturating_add(interval),
            inhibited,
        };
    });
}

/// Starts the idle-lock deadline from the last physical input rather than now; used by automatic
/// recovery so a desktop crash/restart does not reset the user's idle time.
pub(super) fn start_idle_lock_from_last_input(state: &mut DesktopState) {
    let Some(interval) = lock_after_micros(state) else {
        return;
    };
    let activity = state.activity;
    let inhibited = automatic_idle_inhibited(state);
    update_generation_state(state, |generation| {
        generation.idle_lock = IdleLock {
            initialized: true,
            activity_serial: activity.serial,
            deadline_idle_micros: interval,
            inhibited,
        };
    });
}

fn update_idle_lock(state: &mut DesktopState, idle: IdleLock) {
    if !state.generation_state.is_null() && generation_state(state).idle_lock == idle {
        return;
    }
    let mut generation = owned_generation_state(state);
    generation.idle_lock = idle;
    state
        .generation_state
        .write_keeping_policy_version(generation);
}

pub(super) fn idle_lock_needs_settle(state: &DesktopState) -> bool {
    let Some(interval) = lock_after_micros(state) else {
        return false;
    };
    let activity = state.activity;
    let inhibited = automatic_idle_inhibited(state);
    let generation = generation_state(state);
    let locked = generation.locked();
    let idle = generation.idle_lock;
    if !idle.initialized || idle.activity_serial != activity.serial || idle.inhibited != inhibited {
        return true;
    }
    if locked || inhibited {
        return false;
    }
    let _ = interval;
    activity.idle_micros >= idle.deadline_idle_micros
}

/// Exact wake-up [`settle_idle_lock`] would request when [`idle_lock_needs_settle`]
/// is false.
pub(super) fn idle_lock_wake(state: &DesktopState) -> Option<u64> {
    let _interval = lock_after_micros(state)?;
    let generation = generation_state(state);
    if generation.locked() || automatic_idle_inhibited(state) {
        return None;
    }
    let idle = generation.idle_lock;
    if !idle.initialized
        || idle.inhibited
        || idle.activity_serial != state.activity.serial
        || state.activity.idle_micros >= idle.deadline_idle_micros
    {
        return None;
    }
    let remaining = idle.deadline_idle_micros - state.activity.idle_micros;
    Some(remaining.clamp(MIN_DESKTOP_WAKE_MICROS, MAX_DESKTOP_WAKE_MICROS))
}

/// Applies automatic lock policy and contributes its exact next deadline to
/// the desktop's one shared wake request.
pub(super) fn settle_idle_lock(
    state: &mut DesktopState,
    portal_teardown_allowed: bool,
) -> DesktopAction {
    let activity = state.activity;
    let inhibited = automatic_idle_inhibited(state);
    let locked = generation_state(state).locked();
    let Some(interval) = lock_after_micros(state) else {
        return DesktopAction::None;
    };

    let mut idle = generation_state(state).idle_lock;
    if !idle.initialized {
        // Grants a full interval on initialization (including upgrades from pre-autolock
        // generations) rather than locking immediately; recovery uses
        // start_idle_lock_from_last_input instead.
        idle = IdleLock {
            initialized: true,
            activity_serial: activity.serial,
            deadline_idle_micros: activity.idle_micros.saturating_add(interval),
            inhibited,
        };
    } else if idle.activity_serial != activity.serial {
        idle.activity_serial = activity.serial;
        // The age is measured from this exact input, so the configured
        // interval itself is its deadline even when delivery was delayed.
        idle.deadline_idle_micros = interval;
    }

    if locked {
        idle.inhibited = inhibited;
        update_idle_lock(state, idle);
        return DesktopAction::None;
    }
    if inhibited {
        idle.inhibited = true;
        update_idle_lock(state, idle);
        return DesktopAction::None;
    }
    if idle.inhibited {
        // The final inhibitor ending is an explicit grace boundary: a person
        // does not return to a machine which locks the instant a video or
        // recording stops after having been idle for a long time.
        idle.inhibited = false;
        idle.deadline_idle_micros = activity.idle_micros.saturating_add(interval);
    }
    if activity.idle_micros >= idle.deadline_idle_micros {
        update_idle_lock(state, idle);
        if generation_state(state).has_portal_work() && !portal_teardown_allowed {
            // Restore/migration cannot emit broker teardown actions; defer lock a tick so lock and
            // portal teardown stay atomic.
            request_wake(state, MIN_DESKTOP_WAKE_MICROS);
            return DesktopAction::None;
        }
        return lock_desktop_for(state, LockReason::Idle);
    }
    let remaining = idle.deadline_idle_micros - activity.idle_micros;
    update_idle_lock(state, idle);
    request_wake(
        state,
        remaining.clamp(MIN_DESKTOP_WAKE_MICROS, MAX_DESKTOP_WAKE_MICROS),
    );
    DesktopAction::None
}

/// Why this desktop locked itself, as the journal names it. The broker names the locks it raises
/// in the same words: `sleep`, `resume`, `unseen_sleep`, `login_request` and `disturbance`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LockReason {
    /// The person asked for it.
    Person,
    /// Nobody used the machine for the chosen time.
    Idle,
    Lid,
    /// The person, or the idle or lid policy, asked the machine to sleep.
    Sleep,
}

impl LockReason {
    fn name(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Idle => "idle",
            Self::Lid => "lid",
            Self::Sleep => "sleep",
        }
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static LOGGED_LOCKS: RefCell<Vec<LockReason>> = const { RefCell::new(Vec::new()) };
}

/// Locks because the person asked for it.
pub(super) fn lock_desktop(state: &mut DesktopState) -> DesktopAction {
    lock_desktop_for(state, LockReason::Person)
}

/// Raises the lock screen and cancels in-flight desktop interactions (pointer grabs, menus/panels,
/// half-made Super tap) so stale grabs or prompts cannot wait behind the curtain.
pub(super) fn lock_desktop_for(state: &mut DesktopState, reason: LockReason) -> DesktopAction {
    if !generation_state(state).locked() {
        eprintln!("session_locked reason={}", reason.name());
        #[cfg(test)]
        LOGGED_LOCKS.with_borrow_mut(|logged| logged.push(reason));
    }
    // Cancel unlock and polkit before establish_lock_curtain so polkit restores focus first and PAM
    // attempt ID is still known.
    let unlock_action = cancel_lock_attempt(state);
    let device_action = cancel_lock_devices(state);
    let authentication_action = cancel_polkit_prompt(state);
    // A picture still being saved is not saved, and a saver waiting for its
    // file to be written is told so at once.
    let picture_action =
        end_picture_save_at_curtain(state).map_or(DesktopAction::None, picture_save_refused);
    // Decoration over the curtain this very answer raises, never in place
    // of any of it.
    begin_lock_scene(state);
    establish_lock_curtain(state);
    // Actions run immediately after the broker adopts this curtained state.
    // Stopping here makes the curtain and the end of every application stream
    // one transaction: unlock can never reveal or resume an old approval.
    desktop_actions([
        unlock_action,
        device_action,
        authentication_action,
        picture_action,
        cancel_dictation(state),
        stop_all_portal_work(state, portal::Refusal::Locked),
    ])
}

/// Establish the local curtain even on restore, which cannot return actions.
/// Power policy completes pending service refusals in its next event.
pub(super) fn establish_lock_curtain(state: &mut DesktopState) {
    establish_lock_curtain_from(state, CurtainOrigin::Raised);
}

/// Establishes the curtain as [`establish_lock_curtain`] does, saying
/// whether this process saw it go up.
pub(super) fn establish_lock_curtain_from(state: &mut DesktopState, origin: CurtainOrigin) {
    keyboard_aids::cancel_pending_slow_key();
    LOCK_OBSERVATION.with(|value| *value.borrow_mut() = LockObservation::default());
    set_held_key(None);
    let previous = generation_state(state).lock;
    let focused = previous
        .and_then(|lock| lock.restore_focus)
        .or(state.focused_window);
    // Clears the entire conversation alongside the secret so no retained prompt survives for a
    // cleared lock state; power paths reach here without an action slot to cancel the broker side.
    clear_lock_conversation();
    // Ask for public cards immediately. The curtain and its password field
    // never wait for the readers to finish.
    refresh_lock_forecast();
    refresh_lock_cards();
    set_tray_menu(None);
    update_generation_state(state, |generation| {
        if let Some(ShutdownState::Running(transaction)) = generation.shutdown.as_ref() {
            if transaction.query_sent || transaction.end_sent {
                generation.cancel_restored_shutdown = Some(transaction.transaction);
            }
        }
        generation.shutdown = None;
        generation.session_end_directive = None;
        generation.lock = Some(Lock {
            keyboard_settle_micros: previous.map_or(SWITCH_USER_SETTLE_MICROS, |lock| {
                lock.keyboard_settle_micros
            }),
            restore_focus: focused,
            attempt: previous.map_or(0, |lock| lock.attempt),
            cooldown_micros: previous.map_or(0, |lock| lock.cooldown_micros),
            switch_user_settle_micros: previous.map_or(SWITCH_USER_SETTLE_MICROS, |lock| {
                lock.switch_user_settle_micros
            }),
            devices: fresh_lock_devices(previous, origin),
            ..Lock::default()
        });
        generation.drag = None;
        generation.pending_drag = None;
        generation.resize = None;
        generation.bar_drag = None;
        generation.settings = None;
        generation.calendar = None;
        generation.time_settings = None;
        generation.warning_window = None;
        generation.window_menu = None;
        generation.menu_output = None;
        generation.snip = None;
        generation.switcher = None;
        generation.super_tap = false;
        generation.notification_center = None;
        // The curtain never draws notification content. Clearing only the
        // transient keys keeps arrivals and existing records in history while
        // ensuring unlock cannot replay what was visible before the lock.
        generation.notifications.popups.clear();
    });
    // Aborts any pending picture save behind the curtain; lock_desktop refuses the saver before
    // calling here, while restore paths cannot answer it and let it time out.
    end_picture_save_at_curtain(state);
    // The tray's overflow list and an opened notification are the shell's own
    // views rather than desktop state; they go with the panels above, so
    // unlocking never brings either back.
    close_tray_overflow();
    close_notification_detail();
    // The screen owns the keyboard from the moment it goes up, not from the
    // next migration: a window that kept focus through this response would be
    // handed the first characters of the passphrase.
    state.focused_window = None;
}

/// Consumes every key at the lock screen so neither passphrase input nor shortcuts (e.g. Super+Q)
/// reach hidden clients. Key identity uses layout-independent evdev codes while characters use
/// KeyPress::text from the declared keymap.
pub(super) fn handle_lock_key(state: &mut DesktopState, key: KeyPress) -> (DesktopAction, bool) {
    // A key the broker keeps for itself — the reload and the VT escapes — has
    // been answered already and reaches no client whatever comes back. Reading
    // it as a keystroke would type the W of Super+W into the field.
    if key.broker_owned {
        return (DesktopAction::None, false);
    }
    // Somebody is at the screen: a device that waited out its own timeout is
    // worth asking again.
    arm_lock_devices(state);
    if key.state != ShortcutKeyState::Pressed {
        // Forward key releases (unconsumed) so clients clear keys pressed before lock; broker
        // already swallows lock-held releases.
        return (DesktopAction::None, false);
    }
    if let Some(answer) = compose_lock_key(state, key) {
        return answer;
    }
    if let Some(action) = handle_lock_keyboard_key(state, key) {
        return (action, true);
    }
    let modifiers = key.modifiers;
    // Field accepts input when idle, awaiting the first prompt, or showing a prompt, but swallows
    // keys while a response is in flight with PAM so they aren't discarded on reply; Enter, Escape,
    // pager, and forecast keys always work.
    let live = generation_state(state).lock.is_some_and(lock_field_is_live);
    let mut begun = DesktopAction::None;
    let edited = match key.evdev_code {
        BACKSPACE_EVDEV_CODE if live => Some(pop_lock_secret()),
        DELETE_EVDEV_CODE if live && lock_secret_selected() => Some(pop_lock_secret()),
        ESCAPE_EVDEV_CODE => {
            let action = cancel_lock_attempt(state);
            observe_explicit_lock_reset();
            return (action, true);
        }
        // PAM may say more than the card has room for, so its messages page
        // rather than scrolling past unread.
        PAGE_UP_EVDEV_CODE | PAGE_DOWN_EVDEV_CODE => {
            LOCK_CONVERSATION.with(|value| {
                let mut value = value.borrow_mut();
                value.page = if key.evdev_code == PAGE_UP_EVDEV_CODE {
                    value.page.saturating_sub(1)
                } else {
                    value.page.saturating_add(1)
                };
            });
            None
        }
        CLEAR_LINE_EVDEV_CODE if live && modifiers.ctrl => {
            clear_lock_secret();
            observe_explicit_lock_reset();
            Some(0)
        }
        SELECT_ALL_EVDEV_CODE if live && modifiers.ctrl && !modifiers.alt && !modifiers.logo => {
            Some(select_lock_secret())
        }
        RETURN_EVDEV_CODE | KEYPAD_ENTER_EVDEV_CODE => {
            return (offer_lock_passphrase(state), true);
        }
        // Forecast card keys (Left/Right) never conflict with the single-caret field, which has no
        // cursor movement or Tab focus navigation and already swallows those keys.
        LEFT_EVDEV_CODE | RIGHT_EVDEV_CODE if modifiers_are_bare(modifiers) => {
            step_lock_forecast(state, key.evdev_code == RIGHT_EVDEV_CODE);
            None
        }
        UP_EVDEV_CODE | DOWN_EVDEV_CODE if modifiers_are_bare(modifiers) => {
            turn_lock_forecast(state, true);
            None
        }
        TAB_EVDEV_CODE if modifiers_are_bare(modifiers) => {
            turn_lock_forecast(state, false);
            None
        }
        // Everything else is either a character or nothing. A character held
        // with Ctrl, Alt, or Super is a shortcut somebody aimed at the desktop
        // behind the screen, and the screen swallows it rather than typing it.
        _ => key
            .text
            .filter(|_| {
                live && !modifiers.ctrl
                    && (!modifiers.alt || state.keyboard.other_modifiers)
                    && !modifiers.logo
            })
            .map(|character| {
                let typed = push_lock_secret(character);
                // Opens the PAM attempt after pushing the first character so the transaction starts
                // with that character already in the field rather than discarding it.
                begun = begin_lock_attempt_if_idle(state);
                typed
            }),
    };
    if let Some(typed) = edited {
        update_generation_state(state, |generation| {
            if let Some(lock) = generation.lock.as_mut() {
                lock.typed = typed;
            }
        });
    }
    (begun, true)
}

/// Predicate shared with rendering so the caret is drawn only when typed characters will actually
/// land in the field.
pub(super) fn lock_field_is_live(lock: Lock) -> bool {
    lock.checking.is_none()
        || with_lock_conversation(|conversation| {
            conversation.prompt.is_some() || conversation.awaiting_first_question
        })
}

/// Submits the current prompt's response once or starts a pre-typed attempt; Enter while PAM is
/// checking or a retry cooldown is running never starts another transaction.
pub(super) fn offer_lock_passphrase(state: &mut DesktopState) -> DesktopAction {
    let Some(lock) = generation_state(state).lock else {
        return DesktopAction::None;
    };
    if lock.cooldown_micros > 0 {
        return DesktopAction::None;
    }
    if let Some(attempt) = lock.checking {
        let prompt = LOCK_CONVERSATION.with(|value| {
            let mut value = value.borrow_mut();
            // Nothing to submit to yet, and the module is still on its way to
            // asking. Hold the Enter for the question rather than dropping it.
            if value.prompt.is_none() && value.awaiting_first_question {
                value.submit_when_asked = true;
            }
            value.prompt.take()
        });
        let Some(prompt) = prompt else {
            return DesktopAction::None;
        };
        let response = match take_lock_secret() {
            Ok(response) => response,
            Err(error) => return answer_unavailable(state, &error),
        };
        LOCK_OBSERVATION.with(|value| {
            value.borrow_mut().submitted = Some((attempt, prompt.serial));
        });
        update_generation_state(state, |generation| {
            if let Some(lock) = generation.lock.as_mut() {
                lock.typed = 0;
            }
        });
        return DesktopAction::RespondSession {
            attempt,
            prompt: prompt.serial,
            response,
        };
    }
    begin_lock_attempt(state, lock)
}

/// Opens a PAM transaction only when idle and outside retry cooldown, keeping these guards
/// centralized instead of duplicated at every field input caller.
fn begin_lock_attempt_if_idle(state: &mut DesktopState) -> DesktopAction {
    let Some(lock) = generation_state(state).lock else {
        return DesktopAction::None;
    };
    if lock.checking.is_some() || lock.cooldown_micros > 0 {
        return DesktopAction::None;
    }
    begin_lock_attempt(state, lock)
}

/// Starts a PAM transaction while preserving characters already typed to initiate it, dropping any
/// stale prompt, notes, and serial from a prior attempt.
fn begin_lock_attempt(state: &mut DesktopState, lock: Lock) -> DesktopAction {
    // Use RLIMIT_CORE, never PR_SET_DUMPABLE=0: session bus activates services via /proc/<pid>/exe.
    if seeddesk_core::authentication::forbid_core_dumps().is_err() {
        update_generation_state(state, |generation| {
            generation.lock.as_mut().unwrap().answer = Some(LockAnswer::Unavailable)
        });
        return DesktopAction::None;
    }
    let attempt = lock.attempt;
    LOCK_OBSERVATION.with(|value| {
        let mut value = value.borrow_mut();
        value.submitted = None;
        value.completion = None;
    });
    reset_lock_conversation();
    let typed = lock_secret_length();
    LOCK_CONVERSATION.with(|value| value.borrow_mut().awaiting_first_question = true);
    update_generation_state(state, |generation| {
        if let Some(lock) = generation.lock.as_mut() {
            lock.attempt = lock.attempt.saturating_add(1);
            lock.checking = Some(attempt);
            lock.answer = None;
            lock.typed = typed;
        }
    });
    DesktopAction::AuthenticateSession {
        attempt,
        credential: SessionCredential::Password,
    }
}

/// Lowers the lock screen, restores pre-lock keyboard focus, and cancels any still-pending device
/// unlock attempts.
fn lift_lock(state: &mut DesktopState) -> DesktopAction {
    let Some(lock) = generation_state(state).lock else {
        return DesktopAction::None;
    };
    let cancellations = device_cancellations(lock, None);
    let restore = lock
        .restore_focus
        .filter(|window| window_is_shown(state, *window))
        .or_else(|| topmost_shown_window(state));
    clear_lock_conversation();
    update_generation_state(state, |generation| {
        generation.lock = None;
        generation.lock_keyboard = None;
    });
    state.focused_window = restore;
    restart_idle_lock_interval(state);
    crate::cue::play_event(crate::cue::Event::Unlock);
    // Only now, with the session the person's again: the scene delays
    // nothing and claims no press.
    begin_session_scene(seeddesk_ui::appearance::theme::scenes::Moment::Unlock);
    desktop_actions(cancellations)
}

/// A device said yes. The password conversation, if one is open, ends with
/// the curtain rather than being left with the broker.
pub(super) fn unlock_by_device(state: &mut DesktopState, _attempt: u64) -> DesktopAction {
    let cancel = cancel_lock_attempt(state);
    let rest = lift_lock(state);
    desktop_actions([cancel, rest])
}

/// Requests the display manager greeter when Switch user is clicked after settle
/// (switch_user_settle_micros == 0); this login stays locked behind the greeter.
pub(super) fn switch_user_at(state: &DesktopState) -> Option<DesktopAction> {
    let lock = generation_state(state).lock?;
    let button = lock_switch_user_button_at(state)?;
    (button.contains(state.pointer) && lock.switch_user_settle_micros == 0)
        .then_some(DesktopAction::SwitchUser)
}

/// Lifts the lock screen on external unlock (greeter or loginctl unlock-session) and abandons any
/// open passphrase conversation.
pub(super) fn answer_machine_unlock(state: &mut DesktopState) -> DesktopAction {
    if !state.power.unlock_requested || !generation_state(state).locked() {
        return DesktopAction::None;
    }
    let cancel = cancel_lock_attempt(state);
    let rest = lift_lock(state);
    desktop_actions([cancel, rest])
}

/// Applies the broker's PAM outcome, discarding replies for stale attempt IDs (expected when a
/// generation reloads mid-check and forgets the prior attempt).
pub(super) fn resolve_lock_attempt(
    state: &mut DesktopState,
    attempt: u64,
    outcome: AuthenticationOutcome,
) -> DesktopAction {
    if let Some(action) = resolve_device_attempt(state, attempt, outcome) {
        return action;
    }
    let Some(lock) = generation_state(state).lock else {
        return DesktopAction::None;
    };
    if lock.checking != Some(attempt) {
        return DesktopAction::None;
    }
    LOCK_OBSERVATION.with(|value| {
        let mut value = value.borrow_mut();
        value.completion = Some(WidgetAuthenticationCompletion {
            attempt,
            prompt: value
                .submitted
                .filter(|submitted| submitted.0 == attempt)
                .map(|submitted| submitted.1),
            result: match outcome {
                AuthenticationOutcome::Accepted => WidgetAuthenticationResult::Accepted,
                AuthenticationOutcome::Rejected { .. } | AuthenticationOutcome::Deferred { .. } => {
                    WidgetAuthenticationResult::Rejected
                }
                AuthenticationOutcome::Faulted {
                    fault: CredentialFault::Cancelled,
                } => WidgetAuthenticationResult::Cancelled,
                AuthenticationOutcome::Faulted { .. } => WidgetAuthenticationResult::Faulted,
            },
        });
    });
    // Preserve the secret on Deferred outcomes: no transaction opened or consumed input, so
    // clearing here would submit the remaining typed tail alone as a wrong password if the local
    // cooldown expires before the broker's.
    if !matches!(outcome, AuthenticationOutcome::Deferred { .. }) {
        clear_lock_secret();
    }
    let typed = lock_secret_length();
    LOCK_CONVERSATION.with(|conversation| {
        let mut conversation = conversation.borrow_mut();
        conversation.prompt = None;
        // This attempt will ask nothing further, so nothing typed from here is
        // a continuation of it. The next characters begin the next one.
        conversation.awaiting_first_question = false;
    });
    let (answer, cooldown_micros) = match outcome {
        AuthenticationOutcome::Accepted => {
            // Restores pre-lock keyboard focus via lift_lock; if that window closed behind the
            // curtain (e.g. from retiring a pending file dialog), focus falls back to the
            // front-most window so keys aren't ignored until a click.
            return lift_lock(state);
        }
        AuthenticationOutcome::Rejected {
            retry_after_micros: wait,
        } => (LockAnswer::Refused, wait),
        AuthenticationOutcome::Deferred {
            retry_after_micros: wait,
        } => (LockAnswer::TooSoon, wait),
        AuthenticationOutcome::Faulted { fault } => (
            match fault {
                CredentialFault::SecretTooLong => LockAnswer::TooLong,
                CredentialFault::Unreadable => LockAnswer::Unavailable,
                CredentialFault::HelperFailed => LockAnswer::HelperFailed,
                CredentialFault::AccountRefused => LockAnswer::AccountRefused,
                CredentialFault::TokenExpired => LockAnswer::TokenExpired,
                CredentialFault::AttemptsExceeded => LockAnswer::AttemptsExceeded,
                CredentialFault::Cancelled => LockAnswer::Cancelled,
                CredentialFault::TimedOut => LockAnswer::TimedOut,
            },
            0,
        ),
    };
    update_generation_state(state, |generation| {
        if let Some(lock) = generation.lock.as_mut() {
            lock.checking = None;
            lock.typed = typed;
            lock.answer = Some(answer);
            lock.cooldown_micros = cooldown_micros.min(MAX_LOCK_COOLDOWN_MICROS);
        }
    });
    DesktopAction::None
}

/// Counts the wait between attempts down by the time the broker says really
/// passed, and opens the transaction a person typed during it.
pub(super) fn advance_lock(state: &mut DesktopState, elapsed_micros: u64) -> DesktopAction {
    let Some(lock) = generation_state(state).lock else {
        return DesktopAction::None;
    };
    advance_lock_devices(state, elapsed_micros);
    if lock.keyboard_settle_micros > 0 {
        update_generation_state(state, |generation| {
            if let Some(lock) = generation.lock.as_mut() {
                lock.keyboard_settle_micros =
                    lock.keyboard_settle_micros.saturating_sub(elapsed_micros);
            }
        });
    }
    if lock.switch_user_settle_micros > 0 {
        update_generation_state(state, |generation| {
            if let Some(lock) = generation.lock.as_mut() {
                lock.switch_user_settle_micros = lock
                    .switch_user_settle_micros
                    .saturating_sub(elapsed_micros);
            }
        });
    }
    if lock.cooldown_micros == 0 {
        return DesktopAction::None;
    }
    let left = lock.cooldown_micros.saturating_sub(elapsed_micros);
    update_generation_state(state, |generation| {
        if let Some(lock) = generation.lock.as_mut() {
            lock.cooldown_micros = left;
            // A wait that has run out takes its message with it: what the
            // field then shows is an invitation to try again, which is what
            // the screen would have said had nothing been refused.
            if left == 0 && lock.answer == Some(LockAnswer::TooSoon) {
                lock.answer = None;
            }
        }
    });
    // Allows typing during retry cooldown and opens the attempt once the wait hits zero if the
    // field is non-empty (without auto-submitting, so the trailing Enter submits normally).
    if left == 0 && lock_secret_length() != 0 {
        return begin_lock_attempt_if_idle(state);
    }
    DesktopAction::None
}

/// Reconciles displayed dot count against process-local LOCK_SECRET on every request rather than
/// trusting inherited state, so a generation reload never shows stale dots for an empty buffer.
pub(super) fn settle_lock(state: &mut DesktopState) {
    settle_lock_devices(state);
    let Some(lock) = generation_state(state).lock else {
        // Nothing is locked, so nothing may be held. A passphrase left in the
        // buffer by an unlock, a reload, or a screen that never submitted is
        // erased here rather than kept for the next lock to inherit.
        if lock_secret_length() != 0 {
            clear_lock_secret();
        }
        // Discard displayed cards and request fresh data on the next lock.
        // A reader already in flight may finish without holding up unlock.
        forget_lock_forecast();
        forget_lock_cards();
        return;
    };
    // Take completed card reads on the existing ticks. The forecast refreshes once
    // a minute, other publishers once a second. Restate the forecast's view:
    // a replacement generation may inherit a strip that has since run out.
    refresh_lock_forecast();
    refresh_lock_cards();
    settle_lock_forecast(state);
    let typed = lock_secret_length();
    if lock.typed != typed {
        update_generation_state(state, |generation| {
            if let Some(lock) = generation.lock.as_mut() {
                lock.typed = typed;
            }
        });
    }
}
