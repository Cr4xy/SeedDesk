//! Immediate placeholder frames open via `window_open`/`launch_outline`, claim pointer presses to
//! shield windows behind, and take focus only when a window is expected (timing out marks the
//! program windowless).
//! Frames are withheld for already-running programs and for web URLs while any browser runs because
//! the handoff process exits without opening a window.
use super::*;
use seeddesk_ui::appearance::skin;

/// Low bits encode the virtual desktop; upper bits hold the per-generation launch serial so frames,
/// keyboard holds, and exits bind to one launch rather than a desktop.
const LAUNCH_CONTEXT_DESKTOP_BITS: u32 = 8;
const LAUNCH_CONTEXT_DESKTOP_MASK: u64 = (1 << LAUNCH_CONTEXT_DESKTOP_BITS) - 1;

/// Frames standing at once. A person starts one thing at a time; the bound is
/// what keeps a script that starts twenty from covering the desktop in them.
pub(super) const MAX_LAUNCH_PLACEHOLDERS: usize = 4;
pub(super) const LAUNCH_PLACEHOLDER_PATIENCE_MICROS: u64 = 12_000_000;
/// Original theme's `motion.launch_outline` handover duration that tests assert against; the real
/// window is always shown immediately without holding content back for an animation.
#[cfg(test)]
pub(super) const LAUNCH_HANDOVER_MICROS: u64 = 140_000;

pub(super) fn launch_outline() -> Option<seeddesk_ui::appearance::theme::motion::Transition> {
    seeddesk_ui::appearance::motion::running(|motion| motion.launch_outline)
}
/// A waiting frame does not move, so it buys only the round trips that let it
/// notice it has waited too long.
pub(super) const LAUNCH_PLACEHOLDER_FRAME_MICROS: u64 = 250_000;
pub(super) const MAX_REMEMBERED_PROGRAMS: usize = 48;

pub(super) fn launch_placeholder_body_rgba() -> [u8; 4] {
    shell_rgba(|palette| palette.launch_placeholder)
}

pub(super) fn launch_frame_in_sight(state: &DesktopState, frame: &LaunchPlaceholder) -> bool {
    desktop_shown_at(state, rectangle_middle(frame.rectangle)) == usize::from(frame.desktop)
}

pub(super) fn launch_context(desktop: usize, serial: u64) -> u64 {
    (serial << LAUNCH_CONTEXT_DESKTOP_BITS) | virtual_desktop_launch_context(desktop)
}

/// The part of a launch context that names the virtual desktop, in the form
/// [`virtual_desktop_from_launch_context`] reads.
pub(super) fn launch_context_desktop_part(context: u64) -> u64 {
    context & LAUNCH_CONTEXT_DESKTOP_MASK
}

/// Per-generation state for pending launches and active launch desktop entries, migrated verbatim
/// across reloads so waiting frames keep awaiting their windows.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct LaunchPlaceholders {
    #[serde(default)]
    pub(super) next_serial: u64,
    #[serde(default)]
    pub(super) waiting: Vec<LaunchPlaceholder>,
    /// Service launches can still produce a window after their frame
    /// disappears, or without a frame at all. Keep their age separately.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) service_launches: BTreeMap<u64, u64>,
    #[serde(default)]
    pub(super) hold: Option<TypingHold>,
    /// Windows of programs nobody here wrote, by window, while they live: what
    /// each is remembered as when it goes.
    #[serde(default)]
    pub(super) tracked: BTreeMap<u64, TrackedLaunch>,
    /// The desktop entry each running launch was started for, by launch
    /// context: what a question about the launch names it by. Removed when the
    /// launch ends.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) entry_ids: BTreeMap<u64, String>,
}

pub(super) const MAX_LAUNCH_ENTRIES: usize = 1024;

pub(super) fn launch_entry_id_fits(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
}

/// Remembers the desktop entry a launch was started for. When the record is
/// full the oldest launch's entry goes, so a new launch is always named.
fn remember_launch_entry(launches: &mut LaunchPlaceholders, context: u64, entry: &str) {
    if context == 0 || !launch_entry_id_fits(entry) {
        return;
    }
    while launches.entry_ids.len() >= MAX_LAUNCH_ENTRIES
        && !launches.entry_ids.contains_key(&context)
    {
        launches.entry_ids.pop_first();
    }
    launches.entry_ids.insert(context, entry.to_owned());
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct LaunchPlaceholder {
    pub(super) context: u64,
    pub(super) desktop: u8,
    pub(super) rectangle: Rect,
    pub(super) title: String,
    #[serde(default)]
    pub(super) application: String,
    /// The name a program nobody here wrote is remembered under, which is the
    /// desktop entry the launch was aimed at.
    #[serde(default)]
    pub(super) program: Option<String>,
    #[serde(default)]
    pub(super) keyboard: bool,
    /// Whether the launch opens a web address, so that the browser it starts
    /// is what this frame waits for.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) web_address: bool,
    #[serde(default)]
    pub(super) age_micros: u64,
}

/// One declared [`KeyboardHold`] and how far it has come.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct TypingHold {
    pub(super) context: u64,
    /// Window ID and state revision when focused; broker delivers held keys on that state, so a
    /// later revision confirms delivery.
    #[serde(default)]
    pub(super) focused: Option<(u64, u64)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct TrackedLaunch {
    pub(super) program: String,
    pub(super) width: i32,
    pub(super) height: i32,
}

/// What is remembered about programs between sessions.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct LaunchMemory {
    #[serde(default)]
    pub(super) sizes: BTreeMap<String, (i32, i32)>,
    /// Programs that outwaited a frame: a tray icon, a service, a command.
    #[serde(default)]
    pub(super) windowless: BTreeSet<String>,
}

impl LaunchMemory {
    fn remember_size(&mut self, program: &str, size: (i32, i32)) {
        self.windowless.remove(program);
        if !self.sizes.contains_key(program) && self.sizes.len() >= MAX_REMEMBERED_PROGRAMS {
            // Nothing orders these by use, and the bound exists only so a
            // profile cannot grow without limit. Whichever sorts first goes.
            self.sizes.pop_first();
        }
        self.sizes.insert(program.to_owned(), size);
    }

    fn remember_windowless(&mut self, program: &str) {
        if !self.windowless.contains(program) && self.windowless.len() >= MAX_REMEMBERED_PROGRAMS {
            self.windowless.pop_first();
        }
        self.windowless.insert(program.to_owned());
    }
}

enum Learned {
    OpensAWindow(String),
    OpensNoWindow(String),
    LastSize(String, (i32, i32)),
}

#[cfg(not(test))]
thread_local! {
    /// Process-local so a replacement worker does not age launches for downtime.
    static LAST_LAUNCH_TICK: Cell<Option<Instant>> = const { Cell::new(None) };
}

fn launch_title(application_id: &str, program: Option<&str>) -> String {
    if let Some(application) = catalog_applications()
        .iter()
        .find(|application| application.id == application_id)
    {
        return catalog_title(application);
    }
    if let Some(program) = program {
        let applications = program::applications();
        if let Some(application) = applications.iter().find(|application| {
            application
                .desktop_id
                .strip_suffix(".desktop")
                .unwrap_or(&application.desktop_id)
                == program
        }) {
            return application.name.clone();
        }
    }
    String::new()
}

fn launch_types_ahead(application_id: &str) -> bool {
    catalog_applications()
        .iter()
        .any(|application| application.id == application_id && application.type_ahead)
}

/// Whether a window arriving now for a desktop launch would be given the
/// keyboard, which is the one condition under which its frame takes it first.
fn launch_takes_keyboard(state: &DesktopState) -> bool {
    !generation_state(state).locked() && !a_portal_dialog_holds_the_keyboard(state)
}

/// Whether a third-party program has an open window on any desktop or a waiting frame; a waiting
/// frame counts because a second launch hands off to that starting instance.
fn program_already_running(
    state: &DesktopState,
    launches: &LaunchPlaceholders,
    program: &str,
) -> bool {
    let wanted = program::launch_key(program.trim());
    let names_it = |other: &str| program::launch_key(other.trim()).eq_ignore_ascii_case(wanted);
    if launches
        .waiting
        .iter()
        .any(|placeholder| placeholder.program.as_deref().is_some_and(names_it))
    {
        return true;
    }
    let window_class = program::declared_window_class(wanted);
    state.windows.iter().any(|window| {
        launches
            .tracked
            .get(&window.id)
            .is_some_and(|tracked| names_it(tracked.program.as_str()))
            || window_of_program(window, names_it, window_class.as_deref())
    })
}

/// Matches a window's client identity against a desktop entry's name, declared window class, or
/// resolved program.
/// Uses ASCII case-insensitive matching because X11 classes are often capitalized and Snap packages
/// (e.g. `firefox_firefox`) emit different window names (`firefox`).
fn window_of_program(
    window: &DesktopWindow,
    names_it: impl Fn(&str) -> bool,
    window_class: Option<&str>,
) -> bool {
    let declared = window.client_app_id.trim();
    !declared.is_empty()
        && (names_it(declared)
            || window_class.is_some_and(|class| class.eq_ignore_ascii_case(declared))
            || program::launch_recipe(declared)
                .is_some_and(|entry| names_it(entry.desktop_id.as_str())))
}

fn opens_a_web_address(application_id: &str, parameters: &BTreeMap<String, Vec<u8>>) -> bool {
    application_id == FILE_OPENER_APPLICATION_ID
        && parameters.get(OPEN_PATH_PARAMETER).is_some_and(|path| {
            let scheme = |prefix: &[u8]| {
                path.get(..prefix.len())
                    .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
            };
            scheme(b"https://") || scheme(b"http://")
        })
}

fn program_takes_web_addresses(program: &str) -> bool {
    let program = program::launch_key(program.trim());
    !program.is_empty()
        && program::launch_recipe(program).is_some_and(|entry| {
            entry.mime_types.iter().any(|kind| {
                kind.eq_ignore_ascii_case("x-scheme-handler/https")
                    || kind.eq_ignore_ascii_case("x-scheme-handler/http")
            })
        })
}

/// Whether any web-address-capable browser is open on any desktop or already starting; because the
/// default browser is resolved only once the file opener runs, any running browser is treated as
/// the target.
fn a_browser_is_running(state: &DesktopState, launches: &LaunchPlaceholders) -> bool {
    launches.waiting.iter().any(|placeholder| {
        placeholder.web_address
            || placeholder
                .program
                .as_deref()
                .is_some_and(program_takes_web_addresses)
    }) || state.windows.iter().any(|window| {
        launches
            .tracked
            .get(&window.id)
            .is_some_and(|tracked| program_takes_web_addresses(&tracked.program))
            || program_takes_web_addresses(&window.client_app_id)
    })
}

pub(super) fn register_application_launches(state: &mut DesktopState, action: &mut DesktopAction) {
    match action {
        DesktopAction::LaunchApplication {
            application_id,
            rectangle,
            launch_context: context,
            size,
            activation_target,
            activation_source,
            service_context,
            parameters,
            kept_open_paths,
            ..
        } => {
            // Record the source repository for repository catalog launches so
            // subsequent direct and relayed service requests keep the launch's
            // original repository even if the catalog later changes.
            if let Some(repository) = catalog_repository_for(application_id) {
                service_context.insert(CATALOG_REPOSITORY_CONTEXT.to_owned(), repository);
                if parameters.contains_key(REPOSITORY_APP_OPEN_PATH_PARAMETER)
                    || parameters.contains_key("open_path")
                {
                    *kept_open_paths = kept_open_paths_for_launch(state, application_id);
                } else {
                    kept_open_paths.clear();
                }
            } else {
                service_context.remove(CATALOG_REPOSITORY_CONTEXT);
                kept_open_paths.clear();
            }
            // The desktop shown where the window is to open, which is the
            // display the press or key was aimed at.
            let desktop = desktop_shown_at(state, rectangle_middle(*rectangle));
            let mut launches = generation_state(state).launches.clone();
            launches.next_serial = launches.next_serial.saturating_add(1);
            *context = launch_context(desktop, launches.next_serial);
            super::portal_notification_clicks::launch_registered(
                service_context.get(super::portal_notification_clicks::CONTEXT_KEY),
                *context,
            );
            dropdown_launch_registered(state, service_context, *context);
            camera_inset_launch_registered(state, service_context, *context);
            super::autostart::autostart_launch_registered(state, service_context, *context);
            startup_launch_registered(state, service_context, *context);
            if let Some(entry) = service_context.get("desktop_application") {
                remember_launch_entry(&mut launches, *context, entry);
            }
            let program = match (&*size, &*activation_target) {
                (LaunchSize::Program, LaunchActivationTarget::ApplicationId { app_id }) => {
                    Some(app_id.clone())
                }
                _ => None,
            };
            let web_address = opens_a_web_address(application_id, parameters);
            let memory = persistent_state(state).launch_memory.clone();
            let framed = *activation_source != LaunchActivationSource::Background
                && !generation_state(state).locked()
                && launches.waiting.len() < MAX_LAUNCH_PLACEHOLDERS
                && !program
                    .as_deref()
                    .is_some_and(|program| memory.windowless.contains(program))
                && !catalog_applications().iter().any(|application| {
                    application.id == *application_id && application.noninteractive
                })
                // Skip placeholder for camera inset so a running recording does not capture it or
                // steal focus.
                && *application_id != CAMERA_APPLICATION_ID
                && !program
                    .as_deref()
                    .is_some_and(|program| program_already_running(state, &launches, program))
                // A running browser is handed the address and opens it in a
                // window it already has; nothing would replace the frame.
                && !(web_address && a_browser_is_running(state, &launches));
            if framed {
                let remembered = program
                    .as_deref()
                    .and_then(|program| memory.sizes.get(program).copied());
                let placeholder_rectangle = remembered
                    .and_then(|(width, height)| {
                        let middle = rectangle_middle(*rectangle);
                        shell_outputs(state)
                            .into_iter()
                            .find(|output| output.rectangle.contains(middle))
                            .map(|output| centered_in_work_area(output, width, height))
                    })
                    .unwrap_or(*rectangle);
                // Only take keyboard when a window is known to appear, otherwise focus would be
                // stranded if none opens.
                let keyboard = launch_takes_keyboard(state)
                    // Only user-initiated launches (`Desktop`) claim focus for the frame;
                    // program-requested launches must prove intent via window activation rather
                    // than letting a frame steal focus.
                    && *activation_source == LaunchActivationSource::Desktop
                    && (*size == LaunchSize::Desktop || remembered.is_some());
                launches.waiting.push(LaunchPlaceholder {
                    context: *context,
                    desktop: u8::try_from(desktop).unwrap_or(0),
                    rectangle: placeholder_rectangle,
                    title: launch_title(application_id, program.as_deref()),
                    application: application_id.clone(),
                    program,
                    keyboard,
                    web_address,
                    age_micros: 0,
                });
                if keyboard {
                    state.focused_window = None;
                    // One hold stands at a time, and the newest launch is the
                    // one being typed at.
                    launches.hold = launch_types_ahead(application_id).then_some(TypingHold {
                        context: *context,
                        focused: None,
                    });
                    // Must be set in the launch response itself, or subsequent in-flight keystrokes
                    // miss the hold.
                    state.keyboard_hold = launches.hold.map(|hold| KeyboardHold {
                        launch_context: hold.context,
                    });
                }
            }
            let service = service_context
                .remove(desktop_access::REPLY)
                .and_then(|r| r.parse::<u64>().ok());
            if service.is_some() {
                if launches.service_launches.len() >= 32 {
                    launches.service_launches.pop_first();
                }
                launches.service_launches.insert(*context, 0);
            }
            update_generation_state(state, |generation| generation.launches = launches);
            if let Some(request) = service {
                let reply = json_service_reply(
                    request,
                    serde_json::json!({"version":1,"result":"dispatched","launch":*context}),
                );
                let launch = std::mem::replace(action, DesktopAction::None);
                *action = desktop_actions([launch, reply]);
            }
        }
        DesktopAction::WithDesktopIntent { operation, .. } => {
            register_application_launches(state, operation);
        }
        DesktopAction::Batch { actions } => {
            for action in actions {
                register_application_launches(state, action);
            }
        }
        _ => {}
    }
}

pub(super) fn launch_is_awaited(state: &DesktopState, application_id: &str) -> bool {
    generation_state(state)
        .launches
        .waiting
        .iter()
        .any(|placeholder| placeholder.application == application_id)
}

fn launched_window(state: &DesktopState, context: u64) -> Option<&DesktopWindow> {
    state.windows.iter().find(|window| {
        window.launch_context == context && window.arrival == WindowArrival::Launched
    })
}

/// Puts the keyboard back where this desktop last held it, for a frame that
/// took it and whose window never came.
fn restore_focus_after_launch(state: &mut DesktopState) {
    let generation = generation_state(state);
    if state.focused_window.is_some() || generation.locked() || generation.authentication.is_some()
    {
        return;
    }
    let remembered = generation.desktops.focuses[usize::from(generation.desktops.active)];
    state.focused_window = remembered
        .filter(|window| window_may_hold_focus(state, *window))
        .or_else(|| {
            let shown = windows_on_active_desktop(state);
            state
                .windows
                .iter()
                .rev()
                .find(|window| {
                    window.mapped && window.presentation.shown && shown.contains(&window.id)
                })
                .map(|window| window.id)
                .filter(|window| window_may_hold_focus(state, *window))
        });
}

pub(super) fn launch_exited(state: &mut DesktopState, context: u64) {
    if context == 0 {
        return;
    }
    camera_inset_launch_exited(state, context);
    if generation_state(state)
        .launches
        .entry_ids
        .contains_key(&context)
        || generation_state(state)
            .launches
            .service_launches
            .contains_key(&context)
    {
        update_generation_state(state, |generation| {
            generation.launches.entry_ids.remove(&context);
            generation.launches.service_launches.remove(&context);
        });
    }
    let launches = generation_state(state).launches.clone();
    let Some(position) = launches
        .waiting
        .iter()
        .position(|placeholder| placeholder.context == context)
    else {
        return;
    };
    // A window of this launch that exists but has not drawn will never draw
    // now, and one that has drawn already replaced the frame.
    let mut launches = launches;
    let ended = launches.waiting.remove(position);
    if launches.hold.is_some_and(|hold| hold.context == context) {
        launches.hold = None;
    }
    update_generation_state(state, |generation| generation.launches = launches);
    if ended.keyboard {
        restore_focus_after_launch(state);
    }
}

pub(super) fn advance_launches(state: &mut DesktopState, elapsed_micros: u64) {
    let launches = &generation_state(state).launches;
    if launches.waiting.is_empty() && launches.service_launches.is_empty() {
        return;
    }
    update_generation_state(state, |generation| {
        generation.launches.service_launches.retain(|_, age| {
            *age = age.saturating_add(elapsed_micros);
            *age <= LAUNCH_PLACEHOLDER_PATIENCE_MICROS
        });
        for placeholder in &mut generation.launches.waiting {
            placeholder.age_micros = placeholder.age_micros.saturating_add(elapsed_micros);
        }
    });
}

/// Disabled in tests so busy machines cannot spuriously exhaust a frame's patience; tests advance
/// time explicitly via [`advance_launches`].
#[cfg(not(test))]
fn advance_launches_by_this_process_clock(state: &mut DesktopState) {
    let now = seeddesk_core::clock::behaviour();
    let elapsed = LAST_LAUNCH_TICK.with(|last| {
        last.replace(Some(now))
            .map_or(Duration::ZERO, |last| now.saturating_duration_since(last))
    });
    advance_launches(
        state,
        u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX),
    );
}

#[cfg(test)]
fn advance_launches_by_this_process_clock(_state: &mut DesktopState) {}

/// Brings every frame, the typing hold and the remembered programs up to date with the desktop as it now stands. What it returns saves what it
/// learned about a program, when it learned something.
pub(super) fn settle_launches(state: &mut DesktopState) -> DesktopAction {
    if state.generation_state.is_null() {
        return DesktopAction::None;
    }
    advance_launches_by_this_process_clock(state);
    let generation = generation_state(state);
    // Every key and every pointer motion passes through here, and nearly all
    // of them find nothing waiting. That answer costs four comparisons.
    if generation.launches.waiting.is_empty()
        && generation.launches.service_launches.is_empty()
        && generation.launches.hold.is_none()
        && generation.launches.tracked.is_empty()
        && state.keyboard_hold.is_none()
    {
        return DesktopAction::None;
    }
    let before = generation.launches.clone();
    let mut launches = before.clone();
    // What this pass learned about programs. The durable profile is read and
    // written only when there is something to add to it.
    let mut learned = Vec::new();
    let locked = generation_state(state).locked();
    let mut keyboard_returned = false;

    let mut waiting = Vec::with_capacity(launches.waiting.len());
    for placeholder in std::mem::take(&mut launches.waiting) {
        let window = launched_window(state, placeholder.context);
        if let Some(window) = window.filter(|window| window.mapped) {
            if let Some(program) = placeholder.program.as_deref() {
                launches.tracked.insert(
                    window.id,
                    TrackedLaunch {
                        program: program.to_owned(),
                        width: window.rectangle.width,
                        height: window.rectangle.height,
                    },
                );
                learned.push(Learned::OpensAWindow(program.to_owned()));
            }
            continue;
        }
        // The person turned to something else: another window was given the
        // keyboard, or another desktop was switched to. The launch goes on and
        // its window arrives as any window does.
        let turned_away = !launch_frame_in_sight(state, &placeholder)
            || (placeholder.keyboard
                && state
                    .focused_window
                    .is_some_and(|focused| window.is_none_or(|window| window.id != focused)));
        if locked || turned_away {
            continue;
        }
        if placeholder.age_micros > LAUNCH_PLACEHOLDER_PATIENCE_MICROS {
            if let Some(program) = placeholder.program.as_deref() {
                learned.push(Learned::OpensNoWindow(program.to_owned()));
            }
            keyboard_returned |= placeholder.keyboard;
            continue;
        }
        waiting.push(placeholder);
    }
    launches.waiting = waiting;
    launches.service_launches.retain(|context, _| {
        !locked && !launched_window(state, *context).is_some_and(|w| w.mapped)
    });

    // Save resized window size only after close so interactive drags do not write the profile per
    // motion.
    launches.tracked.retain(|id, tracked| {
        match state.windows.iter().find(|window| window.id == *id) {
            Some(window) => {
                if !window.presentation.maximized && !window.presentation.fullscreen {
                    tracked.width = window.rectangle.width;
                    tracked.height = window.rectangle.height;
                }
                true
            }
            None => {
                learned.push(Learned::LastSize(
                    tracked.program.clone(),
                    (tracked.width, tracked.height),
                ));
                false
            }
        }
    });

    if let Some(hold) = launches.hold.as_mut() {
        let window = launched_window(state, hold.context);
        let waited_for = launches
            .waiting
            .iter()
            .any(|placeholder| placeholder.context == hold.context);
        let over = match window {
            None => !waited_for,
            Some(window) if state.focused_window == Some(window.id) => {
                match hold.focused {
                    None => {
                        hold.focused = Some((window.id, state.revision));
                        false
                    }
                    // Broker delivers held keys when applying the focusing revision; a later mapped
                    // revision confirms completion.
                    Some((_, revision)) => window.mapped && state.revision > revision,
                }
            }
            Some(window) => window.mapped || state.focused_window.is_some(),
        };
        if locked || over {
            launches.hold = None;
        }
    }
    state.keyboard_hold = launches.hold.map(|hold| KeyboardHold {
        launch_context: hold.context,
    });

    if launches != before {
        update_generation_state(state, |generation| generation.launches = launches);
    }
    if keyboard_returned {
        restore_focus_after_launch(state);
    }
    if learned.is_empty() {
        return DesktopAction::None;
    }
    let remembered = persistent_state(state).launch_memory.clone();
    let mut memory = remembered.clone();
    for learned in learned {
        match learned {
            Learned::OpensAWindow(program) => {
                memory.windowless.remove(&program);
            }
            Learned::OpensNoWindow(program) => memory.remember_windowless(&program),
            Learned::LastSize(program, size) => memory.remember_size(&program, size),
        }
    }
    if memory == remembered {
        return DesktopAction::None;
    }
    update_persistent_state(state, |persistent| persistent.launch_memory = memory);
    DesktopAction::SavePersistentState { request: None }
}

/// Buys the round trips that let a waiting frame notice it has waited too
/// long. Its opening moves on a track of its own and asks for nothing here.
pub(super) fn schedule_launch_wake(state: &mut DesktopState) {
    // Broker rejects any state declaring a keyboard hold while locked or lock_required.
    if state.keyboard_hold.is_some()
        && (state.power.lock_required || generation_state(state).locked())
    {
        state.keyboard_hold = None;
    }
    // Arrival delivery runs before settlement. Wake once more after
    // expiry so an outstanding subscription gets its terminal reply.
    if !generation_state(state).launches.waiting.is_empty()
        || generation_state(state).desktop_watches.waiting_for_window()
    {
        request_wake(state, LAUNCH_PLACEHOLDER_FRAME_MICROS);
    }
}

pub(super) fn launch_placeholder_at(state: &DesktopState) -> Option<u64> {
    placeholder_at(state).map(|placeholder| placeholder.context)
}

fn placeholder_at(state: &DesktopState) -> Option<LaunchPlaceholder> {
    generation_state(state)
        .launches
        .waiting
        .iter()
        .rev()
        .find(|placeholder| {
            launch_frame_in_sight(state, placeholder)
                && placeholder.rectangle.contains(state.pointer)
        })
        .cloned()
}

pub(super) const LAUNCH_PLACEHOLDER_DRAW: WidgetSite = widget_site!(Draw);

/// Expose placeholder in widget tree so pointer picks do not hit controls of covered windows behind
/// it.
pub(super) fn launch_placeholder_widget_node(state: &DesktopState) -> Option<WidgetNode> {
    let placeholder = placeholder_at(state)?;
    let label = if placeholder.title.is_empty() {
        "Opening a window".to_owned()
    } else {
        format!("Opening {}", placeholder.title)
    };
    Some(widget_node(
        widget_label_text(&label).unwrap_or_else(|| "Opening a window".to_owned()),
        "launch_frame",
        false,
        placeholder.rectangle,
        vec![LAUNCH_PLACEHOLDER_DRAW.source()],
    ))
}

/// Draws every waiting frame — opening as its window would open — and every
/// frame on its way off the screen, over the windows and below every bar,
/// menu and panel of the shell's own.
pub(super) fn push_launch_placeholders(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    detail: SceneDetail,
) {
    let generation = generation_state(state);
    for placeholder in generation
        .launches
        .waiting
        .iter()
        .filter(|placeholder| launch_frame_in_sight(state, placeholder))
    {
        super::shell_motion::present_launch_frame(elements, state, placeholder, |elements| {
            draw_launch_frame(elements, state, placeholder, detail);
        });
    }
    super::shell_motion::push_departing_launch_frames(
        elements,
        state,
        |elements, placeholder, outline| {
            if outline {
                draw_launch_outline(elements, state, placeholder);
            } else {
                draw_launch_frame(elements, state, placeholder, detail);
            }
        },
    );
}

fn draw_launch_outline(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    placeholder: &LaunchPlaceholder,
) {
    skin::focus_border(
        &mut ScenePainter::solids(elements, OutputGrid::under(state, state.pointer))
            .clipped_to(&state.outputs),
        &shell_theme(),
        area(placeholder.rectangle),
        focus_border_width(),
        &focus_ring_look(),
    );
}

/// Draws one frame as it stands: a title strip with the program's name over
/// an inert body that claims the pointer, ringed when it took the keyboard.
fn draw_launch_frame(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    placeholder: &LaunchPlaceholder,
    detail: SceneDetail,
) {
    let rectangle = placeholder.rectangle;
    let bar = Rect {
        height: title_bar_height().min(rectangle.height),
        ..rectangle
    };
    // The body claims the pointer: a press aimed at the window that is
    // about to stand here must not reach the one standing behind it.
    skin::card(
        &mut ScenePainter::solids(elements, OutputGrid::under(state, state.pointer))
            .claiming(Claim::Ground)
            .clipped_to(&state.outputs),
        &shell_theme(),
        area(rectangle),
        &shell_look().rest(ink(launch_placeholder_body_rgba())),
        skin::State::REST,
    );
    for (output_index, output) in state.outputs.iter().copied().enumerate() {
        let Some(visible) = rectangle_intersection(bar, output) else {
            continue;
        };
        let _clipped = ClippedSkinScope::enter();
        let from = elements.len();
        push_title_bar_face(
            elements,
            OutputGrid::of(state, output_index),
            bar,
            &[visible],
            TitleBarFace {
                title: &placeholder.title,
                focused: placeholder.keyboard,
                maximized: false,
                controls: false,
                badge: 0,
                live: None,
            },
            None,
            detail,
        );
        clip_elements_from(elements, from, &[visible]);
    }
    if placeholder.keyboard {
        skin::focus_border(
            &mut ScenePainter::solids(elements, OutputGrid::under(state, state.pointer))
                .clipped_to(&state.outputs),
            &shell_theme(),
            area(rectangle),
            focus_border_width(),
            &focus_ring_look(),
        );
    }
}
