//! Unified action catalogue shared by Start, Settings shortcuts, and seeddesk-action so action IDs
//! stay identical across search, bindings, and scripting. Combines built-in desktop actions, app
//! manifest places, and user-saved commands.
use super::*;
use seeddesk_core::desktop_protocol::PowerProfile;

/// The desktop service `seeddesk-action` speaks.
pub(super) const DESKTOP_ACTIONS_SERVICE: &str = "desktop_actions";
const DESKTOP_ACTIONS_VERSION: u32 = 1;
/// How many commands one person keeps. Each is one row in Settings and in
/// Start; this is far above what anyone binds, and keeps the saved desktop
/// within its size bound.
pub(super) const MAX_CUSTOM_COMMANDS: usize = 32;
const MAX_COMMAND_NAME_BYTES: usize = 120;
const MAX_COMMAND_LINE_BYTES: usize = 2048;
const MAX_COMMAND_ARGUMENTS: usize = 256;
/// The largest list reply: the relay carries one packet of at most 64 KiB.
const MAX_LIST_REPLY_BYTES: usize = 60 * 1024;
pub(super) const CUSTOM_COMMAND_PREFIX: &str = "command-";

/// User-saved command kept as typed for editing, split into args by command_arguments on each run
/// and never passed to a shell.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CustomCommand {
    /// Stable within the saved desktop; the identity is `command-<number>`.
    pub(super) number: u32,
    pub(super) name: String,
    pub(super) command: String,
    #[serde(default)]
    pub(super) terminal: bool,
}

impl CustomCommand {
    pub(super) fn id(&self) -> String {
        format!("{CUSTOM_COMMAND_PREFIX}{}", self.number)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DesktopCommand {
    Terminal,
    DropdownTerminal,
    CameraInset,
    CameraSmaller,
    CameraLarger,
    /// Bring the scratchpad's next window out, or put the one in front away.
    Scratchpad,
    /// Send the focused window to the scratchpad, or take it out.
    ScratchpadSend,
    /// Make the focused window a tab of the one before it, or take it out.
    TabGroup,
    StepTab {
        back: bool,
    },
    Files,
    Mutator,
    TaskManager,
    CloseWindow,
    Lock,
    Suspend,
    SessionEnd(SessionDirective),
    Snip,
    SwitchDesktop(usize),
    MoveToDesktop(usize),
    StepDesktop {
        forward: bool,
    },
    TakeToDesktop {
        forward: bool,
    },
    StartMenu,
    /// Not exposed in the action catalogue: requires a held key or swipe to close.
    WindowSwitcher,
    Arrange(ArrowDirection),
    CarryToDisplay(ArrowDirection),
    FocusDirection(ArrowDirection),
    SwapDirection(ArrowDirection),
    Resize,
    Float,
    CycleArrangement,
    ClipboardHistory,
    Emoji,
    ShortcutSheet,
    Dictate,
    Maximize,
    Minimize,
    Fullscreen,
    BarPlace(usize),
    DesktopSettings(SettingsPage),
    /// A place one catalog application declares, by its position in the
    /// active catalog and in that application's places.
    Place {
        application: usize,
        place: usize,
    },
    Custom(u32),
    DoNotDisturb,
    Wireless,
    Bluetooth,
    MuteSound,
    MuteMicrophone,
    PowerMode(PowerProfile),
    /// Choose a theme, by its position in the themes available now.
    Theme(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CatalogAction {
    /// The identity a shortcut binding and `seeddesk-action run` name it by.
    pub(super) id: String,
    pub(super) name: String,
    /// Where the action belongs, said the way a person looks for it: Window,
    /// Session, Settings.
    pub(super) place: String,
    /// Everything a query is matched against, lowercased.
    pub(super) search: String,
    pub(super) command: DesktopCommand,
    /// Which group of Settings' list it stands in, by a name that does not
    /// change with the interface language.
    pub(super) group: String,
    /// Whether Start offers it. The launches already stand there as their
    /// programs, and a bar position means nothing out of the keyboard.
    pub(super) start: bool,
}

/// Built-in actions as (id, English name, English place, search words, command, shown_in_start);
/// IDs matching shortcut declarations share their default keybindings.
fn builtin_actions() -> Vec<(
    String,
    &'static str,
    &'static str,
    &'static str,
    DesktopCommand,
    bool,
)> {
    use DesktopCommand::*;
    let mut actions = vec![
        (
            "terminal".to_owned(),
            "Open SeedTerm",
            "Programs",
            "terminal shell console",
            Terminal,
            false,
        ),
        (
            "dropdown-terminal".to_owned(),
            "Show or hide the drop-down terminal",
            "Programs",
            "terminal shell console quake drop down dropdown scratchpad",
            DropdownTerminal,
            true,
        ),
        (
            "scratchpad".to_owned(),
            "Show or hide the scratchpad",
            "Window",
            "scratchpad set aside hidden special workspace",
            Scratchpad,
            true,
        ),
        (
            "scratchpad-send".to_owned(),
            "Send the window to the scratchpad or take it out",
            "Window",
            "scratchpad set aside hide special workspace",
            ScratchpadSend,
            true,
        ),
        (
            "tab-group".to_owned(),
            "Make the window a tab of the one before, or take it out",
            "Window",
            "tab group tabs stack together combine",
            TabGroup,
            true,
        ),
        (
            "next-tab".to_owned(),
            "Bring the next tab forward",
            "Window",
            "tab group next cycle",
            StepTab { back: false },
            true,
        ),
        (
            "previous-tab".to_owned(),
            "Bring the previous tab forward",
            "Window",
            "tab group previous back cycle",
            StepTab { back: true },
            true,
        ),
        (
            "files".to_owned(),
            "Open File Explorer",
            "Programs",
            "files folders",
            Files,
            false,
        ),
        (
            "mutator".to_owned(),
            "Open Mutator",
            "Programs",
            "change desktop",
            Mutator,
            false,
        ),
        (
            "task-manager".to_owned(),
            "Open Task Manager",
            "Programs",
            "processes kill",
            TaskManager,
            false,
        ),
        (
            "close".to_owned(),
            "Close window",
            "Window",
            "quit exit",
            CloseWindow,
            true,
        ),
        (
            "maximize".to_owned(),
            "Maximize or restore window",
            "Window",
            "maximise fill unmaximize",
            Maximize,
            true,
        ),
        (
            "minimize".to_owned(),
            "Minimize window",
            "Window",
            "minimise hide",
            Minimize,
            true,
        ),
        (
            "fullscreen".to_owned(),
            "Fullscreen on or off",
            "Window",
            "full screen",
            Fullscreen,
            true,
        ),
        (
            "arrange-left".to_owned(),
            "Arrange window to the left",
            "Window",
            "snap tile half left",
            Arrange(ArrowDirection::Left),
            true,
        ),
        (
            "arrange-right".to_owned(),
            "Arrange window to the right",
            "Window",
            "snap tile half right",
            Arrange(ArrowDirection::Right),
            true,
        ),
        (
            "arrange-up".to_owned(),
            "Arrange window upwards",
            "Window",
            "snap tile maximize up",
            Arrange(ArrowDirection::Up),
            true,
        ),
        (
            "arrange-down".to_owned(),
            "Arrange window downwards",
            "Window",
            "snap tile restore down",
            Arrange(ArrowDirection::Down),
            true,
        ),
        (
            "display-left".to_owned(),
            "Move window to the display on the left",
            "Window",
            "monitor screen",
            CarryToDisplay(ArrowDirection::Left),
            true,
        ),
        (
            "display-right".to_owned(),
            "Move window to the display on the right",
            "Window",
            "monitor screen",
            CarryToDisplay(ArrowDirection::Right),
            true,
        ),
        (
            "resize".to_owned(),
            "Resize window with the keyboard",
            "Window",
            "size edge grow shrink",
            Resize,
            true,
        ),
        (
            "float".to_owned(),
            "Float or tile the window",
            "Window",
            "tiling tile float split",
            Float,
            true,
        ),
        (
            "arrangement".to_owned(),
            "Switch how the desktop arranges windows",
            "Desktops",
            "tiling tile split free layout",
            CycleArrangement,
            true,
        ),
        (
            "screenshot".to_owned(),
            "Take a screenshot or recording",
            "Capture",
            "snip capture record video picture print",
            Snip,
            true,
        ),
        (
            "camera-inset".to_owned(),
            "Show or hide the camera",
            "Capture",
            "webcam mirror video call face picture in picture",
            CameraInset,
            true,
        ),
        (
            "camera-smaller".to_owned(),
            "Make the camera smaller",
            "Capture",
            "webcam size shrink",
            CameraSmaller,
            false,
        ),
        (
            "camera-larger".to_owned(),
            "Make the camera larger",
            "Capture",
            "webcam size grow enlarge",
            CameraLarger,
            false,
        ),
        // Start's rail already holds the Clipboard heading this opens.
        (
            "clipboard-history".to_owned(),
            "Open the clipboard history",
            "Clipboard",
            "clipboard history copy paste copied",
            ClipboardHistory,
            false,
        ),
        // Start's rail already holds the Emoji heading this opens.
        (
            "emoji".to_owned(),
            "Type an emoji",
            "Emoji",
            "emoji smiley symbol character picker",
            Emoji,
            false,
        ),
        // Both are keyboard gestures: holding has no meaning anywhere but on
        // the keys, and dictation types into the window the keyboard is in,
        // which Start would stand in front of.
        (
            DICTATION_HOLD_ID.to_owned(),
            "Dictate while the keys are held",
            "Dictation",
            "dictation dictate speech voice talk speak microphone type",
            Dictate,
            false,
        ),
        (
            DICTATION_TOGGLE_ID.to_owned(),
            "Start or finish dictating",
            "Dictation",
            "dictation dictate speech voice talk speak microphone type",
            Dictate,
            false,
        ),
        (
            "keyboard-shortcuts".to_owned(),
            "Show keyboard shortcuts",
            "Keyboard",
            "keys keybindings hotkeys cheat sheet cheatsheet help",
            ShortcutSheet,
            true,
        ),
        (
            "lock".to_owned(),
            "Lock",
            "Session",
            "lock screen",
            Lock,
            true,
        ),
        (
            "suspend".to_owned(),
            "Suspend",
            "Session",
            "sleep standby",
            Suspend,
            true,
        ),
        (
            "log-out".to_owned(),
            "Log out",
            "Session",
            "logout sign out end session",
            SessionEnd(SessionDirective::EndSession),
            true,
        ),
        (
            "restart".to_owned(),
            "Restart",
            "Session",
            "reboot",
            SessionEnd(SessionDirective::Reboot),
            true,
        ),
        (
            "shut-down".to_owned(),
            "Shut down",
            "Session",
            "power off shutdown",
            SessionEnd(SessionDirective::PowerOff),
            true,
        ),
        (
            "do-not-disturb".to_owned(),
            "Do Not Disturb on or off",
            "Notifications",
            "dnd quiet silence notifications alerts busy focus on off",
            DoNotDisturb,
            true,
        ),
        (
            "wifi".to_owned(),
            "Wi-Fi on or off",
            "Network",
            "wifi wi-fi wlan wireless radio internet airplane flight on off",
            Wireless,
            true,
        ),
        (
            "bluetooth".to_owned(),
            "Bluetooth on or off",
            "Bluetooth",
            "bluetooth radio airplane flight on off",
            Bluetooth,
            true,
        ),
        (
            "mute".to_owned(),
            "Sound on or off",
            "Sound",
            "mute unmute audio volume speakers silence quiet on off",
            MuteSound,
            true,
        ),
        (
            "microphone-mute".to_owned(),
            "Microphone on or off",
            "Sound",
            "mute unmute mic input on off",
            MuteMicrophone,
            true,
        ),
        (
            "power-saver".to_owned(),
            "Power mode: power saver",
            "Power",
            "profile battery saver energy eco quiet",
            PowerMode(PowerProfile::PowerSaver),
            true,
        ),
        (
            "power-balanced".to_owned(),
            "Power mode: balanced",
            "Power",
            "profile battery energy normal default",
            PowerMode(PowerProfile::Balanced),
            true,
        ),
        (
            "power-performance".to_owned(),
            "Power mode: performance",
            "Power",
            "profile battery energy fast speed",
            PowerMode(PowerProfile::Performance),
            true,
        ),
        (
            "display-settings".to_owned(),
            "Displays",
            "Desktop settings",
            "monitor screen resolution scale arrangement",
            DesktopSettings(SettingsPage::Displays),
            true,
        ),
        (
            "display-color".to_owned(),
            "Display color",
            "Desktop settings",
            "night light colour temperature",
            DesktopSettings(SettingsPage::Color),
            true,
        ),
        (
            "power-settings".to_owned(),
            "Power and battery",
            "Desktop settings",
            "battery energy sleep",
            DesktopSettings(SettingsPage::Power),
            true,
        ),
    ];
    for (direction, id, focus, swap) in [
        (
            ArrowDirection::Left,
            "left",
            "Focus the window to the left",
            "Swap window with the one to the left",
        ),
        (
            ArrowDirection::Right,
            "right",
            "Focus the window to the right",
            "Swap window with the one to the right",
        ),
        (
            ArrowDirection::Up,
            "up",
            "Focus the window above",
            "Swap window with the one above",
        ),
        (
            ArrowDirection::Down,
            "down",
            "Focus the window below",
            "Swap window with the one below",
        ),
    ] {
        actions.push((
            format!("focus-{id}"),
            focus,
            "Window",
            "keyboard neighbour next",
            FocusDirection(direction),
            true,
        ));
        actions.push((
            format!("swap-{id}"),
            swap,
            "Window",
            "exchange neighbour",
            SwapDirection(direction),
            true,
        ));
    }
    for (forward, step, take) in [
        (
            false,
            "Switch to the previous desktop",
            "Take window to the previous desktop",
        ),
        (
            true,
            "Switch to the next desktop",
            "Take window to the next desktop",
        ),
    ] {
        let which = if forward { "next" } else { "previous" };
        actions.push((
            format!("{which}-desktop"),
            step,
            "Desktops",
            "workspace virtual switch neighbour",
            StepDesktop { forward },
            true,
        ));
        actions.push((
            format!("take-to-{which}-desktop"),
            take,
            "Desktops",
            "workspace virtual send window carry follow",
            TakeToDesktop { forward },
            true,
        ));
    }
    // Start does not offer opening itself.
    actions.push((
        "start-menu".to_owned(),
        "Open or close Start",
        "Desktops",
        "menu launcher programs",
        StartMenu,
        false,
    ));
    for (desktop, (switch, carry)) in DESKTOP_NAMES.iter().copied().enumerate() {
        actions.push((
            format!("desktop-{}", desktop + 1),
            switch,
            "Desktops",
            "workspace virtual switch",
            SwitchDesktop(desktop),
            true,
        ));
        actions.push((
            format!("move-desktop-{}", desktop + 1),
            carry,
            "Desktops",
            "workspace virtual send window",
            MoveToDesktop(desktop),
            true,
        ));
    }
    for (place, name) in BAR_PLACE_NAMES.iter().copied().enumerate() {
        actions.push((
            format!("bar-{}", place + 1),
            name,
            "Bar",
            "taskbar",
            BarPlace(place),
            false,
        ));
    }
    actions
}

/// What the desktop's own action `id` does, without building the rest of
/// the catalogue.
pub(super) fn builtin_command(id: &str) -> Option<DesktopCommand> {
    builtin_actions()
        .into_iter()
        .find(|action| action.0 == id)
        .map(|action| action.4)
}

/// Whole names rather than a formatted number, so each is one translatable
/// text.
const DESKTOP_NAMES: [(&str, &str); DESKTOP_EVDEV_CODES.len()] = [
    ("Switch to desktop 1", "Move window to desktop 1"),
    ("Switch to desktop 2", "Move window to desktop 2"),
    ("Switch to desktop 3", "Move window to desktop 3"),
    ("Switch to desktop 4", "Move window to desktop 4"),
    ("Switch to desktop 5", "Move window to desktop 5"),
    ("Switch to desktop 6", "Move window to desktop 6"),
    ("Switch to desktop 7", "Move window to desktop 7"),
    ("Switch to desktop 8", "Move window to desktop 8"),
    ("Switch to desktop 9", "Move window to desktop 9"),
    ("Switch to desktop 10", "Move window to desktop 10"),
];
const BAR_PLACE_NAMES: [&str; BAR_PLACE_EVDEV_CODES.len()] = [
    "Reach bar position 1",
    "Reach bar position 2",
    "Reach bar position 3",
    "Reach bar position 4",
    "Reach bar position 5",
    "Reach bar position 6",
    "Reach bar position 7",
    "Reach bar position 8",
    "Reach bar position 9",
];

fn theme_action_id(reference: &str) -> String {
    let named = reference
        .chars()
        .map(|letter| {
            if letter.is_ascii_alphanumeric() {
                letter.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>();
    format!("theme-{named}")
}

fn place_id(application: &str, section: &str) -> String {
    format!("open-{application}--{section}")
}

/// The whole catalogue for the saved commands `commands`, in its order:
/// desktop actions, application places, then saved commands.
pub(super) fn catalogue_with(commands: &[CustomCommand]) -> Vec<CatalogAction> {
    let mut actions = builtin_actions()
        .into_iter()
        .map(|(id, name, place, words, command, start)| {
            let group = place.to_lowercase().replace(' ', "-");
            let name = ui_static(name).to_owned();
            let place = ui_static(place).to_owned();
            CatalogAction {
                group,
                search: format!("{name} {place} {id} {words}").to_lowercase(),
                id,
                name,
                place,
                command,
                start,
            }
        })
        .collect::<Vec<_>>();
    let appearance = ui_static("Appearance");
    for (index, available) in seeddesk_ui::appearance::theme::repository::available()
        .themes
        .iter()
        .enumerate()
    {
        let id = theme_action_id(&available.reference);
        if actions.iter().any(|action| action.id == id) {
            continue;
        }
        let name = ui_format(
            "Use the {theme} theme",
            &[("theme", &available.theme.label)],
        );
        let scheme = match available.theme.scheme {
            seeddesk_ui::appearance::theme::Scheme::Dark => "dark night",
            seeddesk_ui::appearance::theme::Scheme::Light => "light day bright",
        };
        actions.push(CatalogAction {
            search: format!("{name} {appearance} {id} theme look colours colors {scheme}")
                .to_lowercase(),
            id,
            name,
            place: appearance.to_owned(),
            group: "appearance".to_owned(),
            command: DesktopCommand::Theme(index),
            start: true,
        });
    }
    for (index, application) in catalog_applications().iter().enumerate() {
        if application.unlisted || application.noninteractive {
            continue;
        }
        let title = catalog_title(application);
        for (place, declared) in application.places.iter().enumerate() {
            let id = place_id(&application.id, &declared.section);
            if actions.iter().any(|action| action.id == id) {
                continue;
            }
            let name = catalog_place_title(declared);
            actions.push(CatalogAction {
                search: format!(
                    "{} {} {}",
                    catalog_place_search(declared),
                    title.to_lowercase(),
                    catalog_search(application)
                ),
                id,
                name,
                place: title.clone(),
                group: "places".to_owned(),
                command: DesktopCommand::Place {
                    application: index,
                    place,
                },
                start: true,
            });
        }
    }
    let label = ui_static("Custom command");
    for command in commands {
        actions.push(CatalogAction {
            id: command.id(),
            search: format!("{} {} {}", command.name, label, command.command).to_lowercase(),
            name: command.name.clone(),
            place: label.to_owned(),
            group: "commands".to_owned(),
            command: DesktopCommand::Custom(command.number),
            start: true,
        });
    }
    actions
}

pub(super) fn catalogue(state: &DesktopState) -> Vec<CatalogAction> {
    let count = desktop_count(state);
    let mut actions = catalogue_with(&persistent_state(state).custom_commands);
    // The desktops the person removed are not offered until they add them.
    actions.retain(|action| match action.command {
        DesktopCommand::SwitchDesktop(desktop) | DesktopCommand::MoveToDesktop(desktop) => {
            desktop < count
        }
        _ => true,
    });
    actions
}

pub(super) fn catalogue_action(state: &DesktopState, id: &str) -> Option<CatalogAction> {
    catalogue(state).into_iter().find(|action| action.id == id)
}

thread_local! {
    /// The saved commands the Start menu's rows were built from. Start builds
    /// its list without the desktop state at hand, so settlement hands it the
    /// commands and drops the list when they change.
    static START_COMMANDS: RefCell<Rc<Vec<CustomCommand>>> = RefCell::new(Rc::new(Vec::new()));
    /// The bindings a press reaches and their keys, handed to Start the same
    /// way, for its sheet of keys and for the keys beside each action.
    static START_KEYS: RefCell<Rc<Vec<(String, String)>>> = RefCell::new(Rc::new(Vec::new()));
    /// Swipes in Settings order for Start's shortcut sheet; initialized to defaults so an unchanged
    /// desktop never triggers a Start row rebuild.
    static START_SWIPES: RefCell<Rc<Vec<(Swipe, String)>>> =
        RefCell::new(Rc::new(start_swipes(&TouchpadGesturePreferences::default())));
}

pub(super) fn adopt_start_commands(state: &DesktopState) {
    let saved = &persistent_state(state).custom_commands;
    START_COMMANDS.with(|held| {
        if held.borrow().as_slice() != saved.as_slice() {
            *held.borrow_mut() = Rc::new(saved.clone());
            MENU_ITEMS.with(|items| *items.borrow_mut() = None);
        }
    });
}

/// Adopt the working bindings' keys for Start, at event settlement. The
/// resolved bindings are cached, so an unchanged desktop costs a pointer
/// comparison here.
pub(super) fn adopt_start_keys(state: &DesktopState) {
    let keys = active_binding_keys(state);
    START_KEYS.with(|held| {
        if !Rc::ptr_eq(&held.borrow(), &keys) && *held.borrow() != keys {
            *held.borrow_mut() = keys;
            MENU_ITEMS.with(|items| *items.borrow_mut() = None);
        }
    });
}

fn start_swipes(preferences: &TouchpadGesturePreferences) -> Vec<(Swipe, String)> {
    SWIPES
        .into_iter()
        .filter(|_| preferences.enabled)
        .map(|swipe| (swipe, preferences.action(swipe).to_owned()))
        .filter(|(_, action)| !action.is_empty())
        .collect()
}

pub(super) fn adopt_start_swipes(state: &DesktopState) {
    let swipes = start_swipes(&touchpad_gesture_preferences(state));
    START_SWIPES.with(|held| {
        if *held.borrow().as_ref() != swipes {
            *held.borrow_mut() = Rc::new(swipes);
            MENU_ITEMS.with(|items| *items.borrow_mut() = None);
        }
    });
}

fn action_mark(
    action: &CatalogAction,
    commands: &[CustomCommand],
    applications: &[CatalogApplication],
) -> WindowMark {
    match action.command {
        DesktopCommand::Place { application, .. } => applications
            .get(application)
            .map_or(WindowMark::Art(WindowIcon::Plain), catalog_window_mark),
        DesktopCommand::Custom(number)
            if commands.iter().any(|c| c.number == number && c.terminal) =>
        {
            WindowMark::Art(WindowIcon::Terminal)
        }
        _ => WindowMark::Art(WindowIcon::Plain),
    }
}

pub(super) fn start_menu_actions() -> Vec<MenuItem> {
    let commands = START_COMMANDS.with(|held| Rc::clone(&held.borrow()));
    let keys = START_KEYS.with(|held| Rc::clone(&held.borrow()));
    let quick = START_QUICK.with(|held| held.borrow().clone());
    let applications = catalog_applications();
    catalogue_with(&commands)
        .into_iter()
        .filter(|action| action.start)
        .filter_map(|action| {
            let (name, detail) = quick_row(&action, &quick)?;
            Some((action, name, detail))
        })
        .map(|(action, name, detail)| MenuItem {
            key: Rc::from(name.to_lowercase().as_str()),
            name: Rc::from(name.as_str()),
            detail: Rc::from(detail.as_str()),
            mark: action_mark(&action, &commands, &applications),
            search: Rc::from(format!("{name} {}", action.search).to_lowercase().as_str()),
            filter: MenuFilter::Actions,
            // A place opens its app, so its row names that app's Asset
            // Repository as the app's own row does.
            repository: match action.command {
                DesktopCommand::Place { application, .. } => applications
                    .get(application)
                    .and_then(|app| app.repository.as_deref())
                    .map(Rc::from),
                _ => None,
            },
            action: MenuAction::Desktop(action.command),
            keys: keys
                .iter()
                .find(|(id, _)| *id == action.id)
                .map(|(_, keys)| Rc::from(keys.as_str())),
        })
        .collect()
}

/// Builds Start's interactive Keyboard shortcuts rows (catalogue order then program launches);
/// omits bindings for programs missing from catalog, leaving Settings to explain why.
pub(super) fn start_menu_shortcuts(catalog: &[program::Application]) -> Vec<MenuItem> {
    let commands = START_COMMANDS.with(|held| Rc::clone(&held.borrow()));
    let keys = START_KEYS.with(|held| Rc::clone(&held.borrow()));
    let applications = catalog_applications();
    let row = |name: &str, detail: &str, mark, action, keys: &str, words: &str| MenuItem {
        key: Rc::from(name.to_lowercase().as_str()),
        search: Rc::from(
            format!("{name} {detail} {keys} {words}")
                .to_lowercase()
                .as_str(),
        ),
        name: Rc::from(name),
        detail: Rc::from(detail),
        mark,
        filter: MenuFilter::Shortcuts,
        repository: None,
        action,
        keys: Some(Rc::from(keys)),
    };
    let mut rows = Vec::new();
    for action in catalogue_with(&commands) {
        if let Some((_, bound)) = keys.iter().find(|(id, _)| *id == action.id) {
            rows.push(row(
                &action.name,
                &action.place,
                action_mark(&action, &commands, &applications),
                MenuAction::Desktop(action.command),
                bound,
                &action.search,
            ));
        }
    }
    let swipes = START_SWIPES.with(|held| Rc::clone(&held.borrow()));
    let touchpad = ui_static("Touchpad");
    for (swipe, id) in swipes.iter() {
        let swiped = ui_static(swipe.name());
        if id == WINDOW_SWITCHER_ACTION {
            rows.push(row(
                ui_static("Walk the window switcher"),
                touchpad,
                WindowMark::Art(WindowIcon::Plain),
                MenuAction::Desktop(DesktopCommand::WindowSwitcher),
                swiped,
                "gesture swipe alt tab",
            ));
        } else if let Some(action) = catalogue_with(&commands)
            .into_iter()
            .find(|action| action.id == *id)
        {
            rows.push(row(
                &action.name,
                touchpad,
                action_mark(&action, &commands, &applications),
                MenuAction::Desktop(action.command),
                swiped,
                &format!("gesture swipe {}", action.search),
            ));
        }
    }
    let programs = ui_static("Programs");
    for (id, bound) in keys.iter() {
        match launch_target(id) {
            Some(LaunchTarget::Registered(app)) => {
                if let Some((index, application)) = applications
                    .iter()
                    .enumerate()
                    .find(|(_, application)| application.id == app)
                {
                    rows.push(row(
                        &catalog_title(application),
                        programs,
                        catalog_window_mark(application),
                        MenuAction::LaunchCatalog(index),
                        bound,
                        "",
                    ));
                } else if let Some(application) = own_application(app) {
                    rows.push(row(
                        ui_static(application.label),
                        programs,
                        WindowMark::Art(application.mark),
                        MenuAction::Launch {
                            application_id: application.application_id,
                            width: application.width,
                            height: application.height,
                        },
                        bound,
                        "",
                    ));
                }
            }
            Some(LaunchTarget::Installed(entry)) => {
                if let Some((index, application)) = catalog
                    .iter()
                    .enumerate()
                    .find(|(_, application)| application.desktop_id == entry)
                {
                    rows.push(row(
                        &application.name,
                        programs,
                        program_icon_name(application)
                            .map_or(WindowMark::Art(WindowIcon::Plain), WindowMark::Picture),
                        MenuAction::LaunchEntry(index),
                        bound,
                        "",
                    ));
                }
            }
            None => {}
        }
    }
    rows
}

fn focused_window_is_fullscreen(state: &DesktopState) -> bool {
    state
        .windows
        .iter()
        .any(|window| state.focused_window == Some(window.id) && window.presentation.fullscreen)
}

/// Does what `command` names. `output` is the display it was asked for on;
/// none means the one under the pointer.
pub(super) fn run_desktop_command(
    state: &mut DesktopState,
    command: DesktopCommand,
    output: Option<ShellOutput>,
) -> DesktopAction {
    use DesktopCommand::*;
    let at = output.or_else(|| pointer_or_first_output(state).map(|(_, output)| output));
    match command {
        Terminal => launch_seedterm(state),
        DropdownTerminal => toggle_dropdown_terminal(state),
        CameraInset => toggle_camera_inset(state),
        CameraSmaller => resize_camera_inset(state, false),
        CameraLarger => resize_camera_inset(state, true),
        Files => launch_file_explorer(state),
        TaskManager => launch_task_manager(state),
        Mutator => application_placement(
            state.pointer,
            &sized_outputs(state),
            MUTATOR_WIDTH,
            MUTATOR_HEIGHT,
        )
        .map_or(DesktopAction::None, |rectangle| {
            launch_registered_application(MUTATOR_APPLICATION_ID, rectangle)
        }),
        CloseWindow => window_to_close(state).map_or(DesktopAction::None, |window| {
            DesktopAction::RequestWindow {
                window,
                request: WindowRequest::Close,
            }
        }),
        Lock => {
            let recording = stop_recording(state);
            desktop_actions([recording, lock_desktop(state)])
        }
        Suspend => request_suspend(state),
        SessionEnd(directive) => {
            if let Some(output) = at {
                begin_shutdown_confirmation(state, output, directive);
            }
            DesktopAction::None
        }
        Snip => {
            if generation_state(state).recording.is_some() {
                stop_recording(state)
            } else {
                open_snip(state)
            }
        }
        SwitchDesktop(desktop) => {
            enter_virtual_desktop(state, desktop);
            DesktopAction::None
        }
        MoveToDesktop(desktop) => {
            if let Some(window) = state.focused_window {
                move_window_to_desktop(state, window, desktop);
            }
            DesktopAction::None
        }
        StepDesktop { forward } => {
            if let Some(desktop) = neighbouring_desktop(state, current_desktop(state), forward) {
                enter_virtual_desktop(state, desktop);
            }
            DesktopAction::None
        }
        TakeToDesktop { forward } => {
            take_window_to_neighbouring_desktop(state, forward);
            DesktopAction::None
        }
        StartMenu => {
            toggle_menu(state);
            DesktopAction::None
        }
        WindowSwitcher => {
            open_switcher(state, false);
            DesktopAction::None
        }
        // A tiled window's place is its tile, so arranging leaves it there,
        // unless it holds a whole screen: it stands over the tiles then.
        Arrange(_) | CarryToDisplay(_)
            if !focused_window_is_fullscreen(state)
                && focused_window_place(state)
                    .is_some_and(|window| window_is_tiled(state, window)) =>
        {
            DesktopAction::None
        }
        Arrange(direction) => {
            arrange_focused_window(state, direction, false);
            DesktopAction::None
        }
        FocusDirection(direction) => {
            focus_in_direction(state, direction);
            DesktopAction::None
        }
        SwapDirection(direction) => {
            swap_in_direction(state, direction);
            DesktopAction::None
        }
        Resize => {
            begin_keyboard_resize(state);
            DesktopAction::None
        }
        Float => {
            toggle_window_floating(state);
            DesktopAction::None
        }
        Scratchpad => {
            toggle_scratchpad(state);
            DesktopAction::None
        }
        ScratchpadSend => {
            toggle_focused_in_scratchpad(state);
            DesktopAction::None
        }
        TabGroup => {
            toggle_focused_tab(state);
            DesktopAction::None
        }
        StepTab { back } => {
            step_tab(state, back);
            DesktopAction::None
        }
        CycleArrangement => {
            cycle_desktop_arrangement(state);
            DesktopAction::None
        }
        // Like the menu's own Super tap, these open nothing under a lock, a
        // prompt or a tool holding the keyboard.
        ClipboardHistory => {
            toggle_menu_heading(state, MenuFilter::Clipboard);
            DesktopAction::None
        }
        ShortcutSheet => {
            toggle_menu_heading(state, MenuFilter::Shortcuts);
            DesktopAction::None
        }
        Emoji => {
            toggle_emoji_menu(state);
            DesktopAction::None
        }
        Dictate => dictation_shortcut(state, None),
        CarryToDisplay(direction) => {
            arrange_focused_window(state, direction, true);
            DesktopAction::None
        }
        Maximize => {
            if let Some(window) = state.focused_window {
                if window_is_maximized(state, window) {
                    unmaximize_window(state, window);
                } else {
                    maximize_window(state, window);
                }
            }
            DesktopAction::None
        }
        Minimize => {
            if let Some(window) = state.focused_window {
                minimize_window(state, window);
            }
            DesktopAction::None
        }
        Fullscreen => {
            if let Some(window) = state.focused_window {
                if focused_window_is_fullscreen(state) {
                    unfullscreen_window(state, window);
                } else {
                    fullscreen_window(state, window);
                }
            }
            DesktopAction::None
        }
        BarPlace(place) => reach_bar_place(state, place),
        DesktopSettings(page) => {
            let index = at.and_then(|output| {
                shell_outputs(state)
                    .iter()
                    .position(|shown| shown.rectangle == output.rectangle)
            });
            if let Some(index) = index {
                open_settings_page(state, index, page, None);
            }
            DesktopAction::None
        }
        Place { application, place } => {
            let Some((id, section)) = catalog_applications().get(application).and_then(|app| {
                app.places
                    .get(place)
                    .map(|place| (app.id.clone(), place.section.clone()))
            }) else {
                return DesktopAction::None;
            };
            reach_application(state, &id, Some(&section), None)
        }
        Custom(number) => {
            let Some(saved) = persistent_state(state)
                .custom_commands
                .iter()
                .find(|command| command.number == number)
                .cloned()
            else {
                return DesktopAction::None;
            };
            let (Some(output), Ok(arguments)) =
                (at, command_arguments(&saved.command, command_home()))
            else {
                return DesktopAction::None;
            };
            let mut action = launch_desktop_command_with_cooperation(
                &arguments,
                saved.terminal,
                None,
                output,
                false,
            );
            // Grants clipboard_without_focus and desktop_tools to direct saved commands (often
            // windowless clipboard/screenshot tools chosen by the user), but withholds them when
            // terminal is true so the spawned terminal does not gain extra privileges.
            if let DesktopAction::LaunchApplication {
                clipboard_without_focus,
                desktop_tools,
                ..
            } = &mut action
            {
                *clipboard_without_focus = !saved.terminal;
                *desktop_tools = !saved.terminal;
            }
            action
        }
        DoNotDisturb => {
            let enabled = !persistent_state(state).do_not_disturb;
            set_notification_do_not_disturb(state, enabled)
        }
        Wireless => {
            let status = crate::system_status::status();
            crate::system_status::ask_for_radio(
                crate::system_status::Radio::Wireless,
                status.network.wireless_off,
            );
            DesktopAction::None
        }
        Bluetooth => {
            let status = crate::system_status::status();
            crate::system_status::ask_for_radio(
                crate::system_status::Radio::Bluetooth,
                !status.bluetooth.powered,
            );
            DesktopAction::None
        }
        MuteSound => {
            if let Some(now) = sound::reading() {
                if let Some(reading) = sound::ask_for(now.percent, !now.muted) {
                    show_the_volume(state, reading);
                }
            }
            DesktopAction::None
        }
        MuteMicrophone => handle_microphone_mute_key(state),
        PowerMode(profile) => request_power_profile(state, profile),
        Theme(index) => {
            if let Some(available) = seeddesk_ui::appearance::theme::repository::available()
                .themes
                .get(index)
            {
                choose_theme(&available.reference);
            }
            DesktopAction::None
        }
    }
}

/// What the quick actions in Start turn over stand at now, read at event
/// settlement so Start names each by what it would do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct QuickState {
    do_not_disturb: bool,
    /// Whether the Wi-Fi radio is on, or none without NetworkManager.
    wireless: Option<bool>,
    /// Whether Bluetooth is on, or none without an adapter.
    bluetooth: Option<bool>,
    /// Whether the sound is muted, or none without a sound server.
    sound_muted: Option<bool>,
    /// Whether the default microphone is muted, or none without one.
    microphone_muted: Option<bool>,
    /// The power modes on offer and the one in use, or none without a power
    /// profile service.
    power: Option<(Vec<PowerProfile>, PowerProfile)>,
    theme: String,
}

fn quick_state(state: &DesktopState) -> QuickState {
    let status = crate::system_status::status();
    QuickState {
        do_not_disturb: persistent_state(state).do_not_disturb,
        wireless: status
            .network
            .service
            .then_some(!status.network.wireless_off),
        bluetooth: status.bluetooth.adapter.then_some(status.bluetooth.powered),
        sound_muted: sound::reading().map(|reading| reading.muted),
        microphone_muted: sound::default_input().muted,
        power: state
            .power
            .power_profiles
            .as_ref()
            .filter(|profiles| profiles.available.len() > 1)
            .map(|profiles| (profiles.available.clone(), profiles.active)),
        theme: seeddesk_ui::appearance::current()
            .preferences
            .theme
            .as_str()
            .to_owned(),
    }
}

thread_local! {
    static START_QUICK: RefCell<QuickState> = RefCell::new(QuickState::default());
}

pub(super) fn adopt_start_quick(state: &DesktopState) {
    let quick = quick_state(state);
    START_QUICK.with(|held| {
        if *held.borrow() != quick {
            *held.borrow_mut() = quick;
            MENU_ITEMS.with(|items| *items.borrow_mut() = None);
        }
    });
}

/// How Start shows one quick action now: its name for what it would do and
/// the line under it, or nothing when there is nothing for it to turn over.
fn quick_row(action: &CatalogAction, quick: &QuickState) -> Option<(String, String)> {
    let named = |name: &'static str| Some((ui_static(name).to_owned(), action.place.clone()));
    let in_use = || {
        Some((
            action.name.clone(),
            format!("{} · {}", action.place, ui_static("in use now")),
        ))
    };
    match action.command {
        DesktopCommand::DoNotDisturb if quick.do_not_disturb => named("Turn Do Not Disturb off"),
        DesktopCommand::DoNotDisturb => named("Turn Do Not Disturb on"),
        DesktopCommand::Wireless => match quick.wireless? {
            true => named("Turn Wi-Fi off"),
            false => named("Turn Wi-Fi on"),
        },
        DesktopCommand::Bluetooth => match quick.bluetooth? {
            true => named("Turn Bluetooth off"),
            false => named("Turn Bluetooth on"),
        },
        DesktopCommand::MuteSound => match quick.sound_muted? {
            true => named("Unmute the sound"),
            false => named("Mute the sound"),
        },
        DesktopCommand::MuteMicrophone => match quick.microphone_muted? {
            true => named("Unmute the microphone"),
            false => named("Mute the microphone"),
        },
        DesktopCommand::PowerMode(profile) => {
            let (available, active) = quick.power.as_ref()?;
            if !available.contains(&profile) {
                None
            } else if *active == profile {
                in_use()
            } else {
                Some((action.name.clone(), action.place.clone()))
            }
        }
        DesktopCommand::Theme(index) => {
            let themes = seeddesk_ui::appearance::theme::repository::available();
            if themes
                .themes
                .get(index)
                .is_some_and(|theme| theme.reference == quick.theme)
            {
                in_use()
            } else {
                Some((action.name.clone(), action.place.clone()))
            }
        }
        _ => Some((action.name.clone(), action.place.clone())),
    }
}

/// Splits line on blanks ('...' literal, "..." escapes \" and \\, outside \ escapes next char,
/// leading ~/ expands home) without a shell, refusing shell metacharacters (pipes, redirections,
/// substitutions) instead of passing them through.
pub(super) fn command_arguments(line: &str, home: &Path) -> Result<Vec<String>, &'static str> {
    if line.len() > MAX_COMMAND_LINE_BYTES {
        return Err("This command is too long.");
    }
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut literal_start = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                started = true;
                literal_start |= word.is_empty();
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => word.push(c),
                        None => return Err("A quotation mark is not closed."),
                    }
                }
            }
            '"' => {
                started = true;
                literal_start |= word.is_empty();
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') if matches!(chars.peek(), Some('"' | '\\')) => {
                            word.push(chars.next().unwrap());
                        }
                        Some(c) => word.push(c),
                        None => return Err("A quotation mark is not closed."),
                    }
                }
            }
            '\\' => match chars.next() {
                Some(c) => {
                    started = true;
                    literal_start |= word.is_empty();
                    word.push(c);
                }
                None => return Err("The command ends with a backslash."),
            },
            '|' | '&' | ';' | '<' | '>' | '$' | '`' | '(' | ')' => {
                return Err("Commands run without a shell. Put pipes and redirections in a script and run the script.");
            }
            c if c.is_whitespace() => {
                if started {
                    words.push(finish_word(std::mem::take(&mut word), literal_start, home));
                    started = false;
                    literal_start = false;
                }
            }
            c => {
                started = true;
                word.push(c);
            }
        }
    }
    if started {
        words.push(finish_word(word, literal_start, home));
    }
    if words.is_empty() || words[0].is_empty() {
        return Err("Type the program to run.");
    }
    if words.len() > MAX_COMMAND_ARGUMENTS || words.iter().any(|word| word.contains('\0')) {
        return Err("This command is too long.");
    }
    Ok(words)
}

/// The folder a leading `~/` names: the session's home, or nothing before the
/// broker has said which that is.
pub(super) fn command_home() -> &'static Path {
    session_home().unwrap_or(Path::new(""))
}

fn finish_word(word: String, literal_start: bool, home: &Path) -> String {
    match word.strip_prefix("~/") {
        Some(rest) if !literal_start => home.join(rest).to_string_lossy().into_owned(),
        _ if word == "~" && !literal_start => home.to_string_lossy().into_owned(),
        _ => word,
    }
}

/// Checks one name and command line the person typed, answering the reason
/// a person can act on when it cannot be saved.
pub(super) fn check_custom_command(
    name: &str,
    command: &str,
    home: &Path,
) -> Result<(String, String), &'static str> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Give the command a name.");
    }
    if name.len() > MAX_COMMAND_NAME_BYTES || name.chars().any(char::is_control) {
        return Err("Use a shorter name of ordinary characters.");
    }
    let command = command.trim();
    command_arguments(command, home)?;
    Ok((name.to_owned(), command.to_owned()))
}

pub(super) fn valid_custom_commands(commands: &[CustomCommand]) -> bool {
    let mut numbers = BTreeSet::new();
    commands.len() <= MAX_CUSTOM_COMMANDS
        && commands.iter().all(|command| {
            numbers.insert(command.number)
                && !command.name.trim().is_empty()
                && command.name.len() <= MAX_COMMAND_NAME_BYTES
                && command.command.len() <= MAX_COMMAND_LINE_BYTES
        })
}

#[derive(Deserialize)]
struct ActionsRequest {
    service: String,
    version: u32,
    operation: String,
    #[serde(default)]
    id: String,
}

fn actions_reply(request: u64, body: serde_json::Value) -> DesktopAction {
    json_service_reply(request, body)
}

pub(super) fn refused(request: u64, reason: &str) -> DesktopAction {
    actions_reply(
        request,
        serde_json::json!({"version":DESKTOP_ACTIONS_VERSION,"result":"refused","reason":reason}),
    )
}

/// Caller must reject sandboxed/portal requests before calling; unsandboxed user processes are
/// trusted except behind a lock screen or prompt.
pub(super) fn handle_desktop_actions_service(
    state: &mut DesktopState,
    request: u64,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let Ok(call) = serde_json::from_slice::<ActionsRequest>(body) else {
        return refused(request, "The request could not be read.");
    };
    if descriptor
        || call.service != DESKTOP_ACTIONS_SERVICE
        || call.version != DESKTOP_ACTIONS_VERSION
    {
        return refused(
            request,
            "This version of seeddesk-action is not supported here.",
        );
    }
    match call.operation.as_str() {
        "list" => {
            let mut listed = Vec::new();
            let mut size = 64;
            for action in catalogue(state) {
                let entry = serde_json::json!({"id":action.id,"name":action.name,"place":action.place,
                    "shortcut":desktop_binding_display(state, &action.id)});
                size += serde_json::to_vec(&entry).map_or(0, |bytes| bytes.len() + 1);
                if size > MAX_LIST_REPLY_BYTES {
                    break;
                }
                listed.push(entry);
            }
            actions_reply(
                request,
                serde_json::json!({"version":DESKTOP_ACTIONS_VERSION,"actions":listed}),
            )
        }
        "run" => {
            if blocked(state) {
                return refused(request, "The desktop is locked or waiting for an answer.");
            }
            let Some(action) = catalogue_action(state, &call.id) else {
                return refused(
                    request,
                    "There is no action by that name. Run seeddesk-action list to see them all.",
                );
            };
            let done = run_desktop_command(state, action.command, None);
            desktop_actions([
                done,
                actions_reply(
                    request,
                    serde_json::json!({"version":DESKTOP_ACTIONS_VERSION,"result":"done"}),
                ),
            ])
        }
        _ => refused(
            request,
            "seeddesk-action asked for something this desktop does not do.",
        ),
    }
}
