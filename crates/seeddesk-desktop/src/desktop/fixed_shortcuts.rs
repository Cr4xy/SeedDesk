use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FixedShortcut {
    PowerOff,
    CaptureToggle,
    Desktop,
    MoveDesktop,
    Switcher,
    Close,
    TaskManager,
    Arrange,
    FocusDirection,
    SwapDirection,
    Resize,
    Float,
    Arrangement,
    Lock,
    Terminal,
    DropdownTerminal,
    CameraInset,
    CameraSmaller,
    CameraLarger,
    Scratchpad,
    ScratchpadSend,
    TabGroup,
    NextTab,
    Files,
    Mutator,
    Bar,
    Print,
    Volume,
    Brightness,
    Microphone,
    Media,
    StartMenu,
    InputMethod,
    ScreenReader,
    FocusBar,
    ZoomToggle,
    ZoomIn,
    ZoomOut,
    ClipboardHistory,
    Emoji,
    ShortcutSheet,
    DictationHold,
    DictationToggle,
}

/// Capture policy is independent of whether Settings offers reassignment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CaptureDisposition {
    Ordinary,
    HostRequired,
}

/// An action and its default physical gesture. Settings and reservations read
/// these same records that dispatch reads; mutable bindings never rewrite input.
#[derive(Clone, Debug)]
pub(super) struct ShortcutDeclaration {
    pub id: String,
    pub action: FixedShortcut,
    pub code: u32,
    pub modifiers: ShortcutModifiers,
    /// Modifiers which are deliberately irrelevant to this fixed gesture.
    pub ignored: u8,
    pub editable: bool,
    pub capture: CaptureDisposition,
}

pub(super) fn modifier_bits(m: ShortcutModifiers) -> u8 {
    u8::from(m.ctrl) | (u8::from(m.alt) << 1) | (u8::from(m.shift) << 2) | (u8::from(m.logo) << 3)
}
fn modifiers(bits: u8) -> ShortcutModifiers {
    ShortcutModifiers {
        ctrl: bits & 1 != 0,
        alt: bits & 2 != 0,
        shift: bits & 4 != 0,
        logo: bits & 8 != 0,
    }
}
impl ShortcutDeclaration {
    pub fn matches(&self, m: ShortcutModifiers, code: u32) -> bool {
        self.code == code && (modifier_bits(m) & !self.ignored) == modifier_bits(self.modifiers)
    }
}

pub(super) fn shortcut_declarations() -> &'static [ShortcutDeclaration] {
    use FixedShortcut::*;
    static DECLARED: std::sync::LazyLock<Vec<ShortcutDeclaration>> =
        std::sync::LazyLock::new(|| {
            let mut items = Vec::new();
            let mut add = |id: String, action, code, bits, ignored, editable| {
                items.push(ShortcutDeclaration {
                    id,
                    action,
                    code,
                    modifiers: modifiers(bits),
                    ignored,
                    editable,
                    capture: match action {
                        CaptureToggle | Lock | PowerOff | Volume | Brightness | Microphone
                        | Media | InputMethod | ScreenReader | FocusBar | ZoomToggle | ZoomIn
                        | ZoomOut => CaptureDisposition::HostRequired,
                        _ => CaptureDisposition::Ordinary,
                    },
                });
            };
            for (id, action, code, bits) in [
                ("terminal", Terminal, TERMINAL_EVDEV_CODE, 8),
                (
                    "dropdown-terminal",
                    DropdownTerminal,
                    DROPDOWN_TERMINAL_EVDEV_CODE,
                    8,
                ),
                ("camera-inset", CameraInset, CAMERA_INSET_EVDEV_CODE, 10),
                (
                    "camera-smaller",
                    CameraSmaller,
                    CAMERA_SMALLER_EVDEV_CODE,
                    10,
                ),
                ("camera-larger", CameraLarger, CAMERA_LARGER_EVDEV_CODE, 10),
                ("scratchpad", Scratchpad, SCRATCHPAD_EVDEV_CODE, 8),
                ("scratchpad-send", ScratchpadSend, SCRATCHPAD_EVDEV_CODE, 12),
                ("tab-group", TabGroup, TAB_GROUP_EVDEV_CODE, 8),
                ("next-tab", NextTab, TAB_EVDEV_CODE, 8),
                ("previous-tab", NextTab, TAB_EVDEV_CODE, 12),
                ("files", Files, FILES_EVDEV_CODE, 8),
                ("mutator", Mutator, MUTATOR_EVDEV_CODE, 8),
                ("task-manager", TaskManager, ESCAPE_EVDEV_CODE, 5),
                ("close", Close, CLOSE_WINDOW_EVDEV_CODE, 2),
                ("lock", Lock, LOCK_EVDEV_CODE, 8),
                ("clipboard-history", ClipboardHistory, PASTE_EVDEV_CODE, 8),
                ("emoji", Emoji, EMOJI_EVDEV_CODE, 8),
                (
                    "keyboard-shortcuts",
                    ShortcutSheet,
                    SHORTCUT_SHEET_EVDEV_CODE,
                    8,
                ),
                // Print alone; held with a modifier it stays the
                // application's own key.
                ("screenshot", Print, PRINT_EVDEV_CODE, 0),
                ("resize", Resize, RESIZE_EVDEV_CODE, 8),
                ("float", Float, TILE_EVDEV_CODE, 8),
                ("arrangement", Arrangement, TILE_EVDEV_CODE, 12),
                (DICTATION_HOLD_ID, DictationHold, DICTATION_EVDEV_CODE, 8),
                (
                    DICTATION_TOGGLE_ID,
                    DictationToggle,
                    DICTATION_EVDEV_CODE,
                    12,
                ),
            ] {
                add(id.into(), action, code, bits, 0, true);
            }
            for (id, action, code, bits) in [
                ("keyboard-capture", CaptureToggle, ESCAPE_EVDEV_CODE, 3),
                ("shutdown", PowerOff, ESCAPE_EVDEV_CODE, 8),
                ("input-method", InputMethod, SPACE_EVDEV_CODE, 8),
                ("screen-reader", ScreenReader, SCREEN_READER_EVDEV_CODE, 10),
                ("zoom-toggle", ZoomToggle, ZOOM_TOGGLE_EVDEV_CODE, 10),
                ("zoom-in", ZoomIn, ZOOM_IN_EVDEV_CODE, 10),
                ("zoom-out", ZoomOut, ZOOM_OUT_EVDEV_CODE, 10),
                ("focus-bar", FocusBar, FOCUS_BAR_EVDEV_CODE, 8),
            ] {
                add(id.into(), action, code, bits, 0, false);
            }
            add("switcher".into(), Switcher, TAB_EVDEV_CODE, 2, 5, false);
            add(
                "menu-left-super".into(),
                StartMenu,
                LEFT_SUPER_EVDEV_CODE,
                0,
                15,
                false,
            );
            add(
                "menu-right-super".into(),
                StartMenu,
                RIGHT_SUPER_EVDEV_CODE,
                0,
                15,
                false,
            );
            // Window and desktop management bindings are user-rebindable: each names its target
            // desktop, direction, or bar position, so dispatch reads the action from the
            // declaration rather than the key that reached it.
            for (at, code) in DESKTOP_EVDEV_CODES.iter().copied().enumerate() {
                add(format!("desktop-{}", at + 1), Desktop, code, 8, 0, true);
                add(
                    format!("move-desktop-{}", at + 1),
                    MoveDesktop,
                    code,
                    12,
                    0,
                    true,
                );
            }
            for (at, code) in BAR_PLACE_EVDEV_CODES.iter().copied().enumerate() {
                add(format!("bar-{}", at + 1), Bar, code, 8, 0, true);
            }
            for (id, code) in [
                ("left", LEFT_EVDEV_CODE),
                ("right", RIGHT_EVDEV_CODE),
                ("up", UP_EVDEV_CODE),
                ("down", DOWN_EVDEV_CODE),
            ] {
                add(format!("arrange-{id}"), Arrange, code, 8, 0, true);
                add(format!("focus-{id}"), FocusDirection, code, 10, 0, true);
                add(format!("swap-{id}"), SwapDirection, code, 9, 0, true);
                if matches!(id, "left" | "right") {
                    add(format!("display-{id}"), Arrange, code, 12, 0, true);
                }
            }
            for (id, action, code) in [
                ("volume-up", Volume, VOLUME_UP_EVDEV_CODE),
                ("volume-down", Volume, VOLUME_DOWN_EVDEV_CODE),
                ("volume-mute", Volume, MUTE_EVDEV_CODE),
                ("brightness-up", Brightness, BRIGHTNESS_UP_EVDEV_CODE),
                ("brightness-down", Brightness, BRIGHTNESS_DOWN_EVDEV_CODE),
                ("keyboard-brightness-toggle", Brightness, 228),
                ("keyboard-brightness-down", Brightness, 229),
                ("keyboard-brightness-up", Brightness, 230),
                ("microphone", Microphone, MICROPHONE_MUTE_EVDEV_CODE),
                ("media-play-pause", Media, PLAY_PAUSE_EVDEV_CODE),
                ("media-play", Media, PLAY_EVDEV_CODE),
                ("media-play-cd", Media, PLAY_CD_EVDEV_CODE),
                ("media-pause", Media, PAUSE_CD_EVDEV_CODE),
                ("media-stop", Media, STOP_CD_EVDEV_CODE),
                ("media-next", Media, NEXT_SONG_EVDEV_CODE),
                ("media-previous", Media, PREVIOUS_SONG_EVDEV_CODE),
            ] {
                add(id.into(), action, code, 0, 15, false);
            }
            items
        });
    &DECLARED
}

pub(super) fn fixed_shortcut(m: ShortcutModifiers, code: u32) -> Option<FixedShortcut> {
    shortcut_declarations()
        .iter()
        .find(|d| d.matches(m, code))
        .map(|d| d.action)
}
impl FixedShortcut {
    /// True for actions (launch, close, lock) where a held key must not fire a second time. Window,
    /// desktop, bar, and capture actions answer every press, even when rebound.
    pub(super) fn once_per_press(self) -> bool {
        use FixedShortcut::*;
        matches!(
            self,
            Terminal
                | DropdownTerminal
                | CameraInset
                | Scratchpad
                | ScratchpadSend
                | TabGroup
                | Files
                | Mutator
                | TaskManager
                | Close
                | Lock
                | DictationHold
                | DictationToggle
        )
    }

    pub(super) fn name(self) -> &'static str {
        use FixedShortcut::*;
        match self {
            PowerOff => "Shut down",
            CaptureToggle => "Enable or release keyboard capture",
            Desktop => "Switch desktop",
            MoveDesktop => "Move window to desktop",
            Switcher => "Switch window",
            Close => "Close window",
            TaskManager => "Open Task Manager",
            Arrange => "Arrange window",
            FocusDirection => "Focus the window in that direction",
            SwapDirection => "Swap window with its neighbour",
            Resize => "Resize window with the keyboard",
            Float => "Float or tile the window",
            Arrangement => "Switch how the desktop arranges windows",
            Lock => "Lock desktop",
            Terminal => "Open SeedTerm",
            DropdownTerminal => "Show or hide the drop-down terminal",
            CameraInset => "Show or hide the camera",
            CameraSmaller => "Make the camera smaller",
            CameraLarger => "Make the camera larger",
            Scratchpad => "Show or hide the scratchpad",
            ScratchpadSend => "Send the window to the scratchpad or take it out",
            TabGroup => "Make the window a tab of the one before, or take it out",
            NextTab => "Bring the next tab forward",
            Files => "Open File Explorer",
            Mutator => "Open Mutator",
            Bar => "Reach window bar position",
            Print => "Screenshot or recording",
            Volume => "Change volume",
            Brightness => "Change brightness",
            Microphone => "Mute the microphone",
            Media => "Control media playback",
            StartMenu => "Open the application menu with a Super tap",
            InputMethod => "Switch the input method on or off",
            ScreenReader => "Turn the screen reader on or off",
            FocusBar => "Move the keyboard to the bar",
            ZoomToggle => "Turn screen magnification on or off",
            ZoomIn => "Magnify the screen more",
            ZoomOut => "Magnify the screen less",
            ClipboardHistory => "Open the clipboard history",
            Emoji => "Type an emoji",
            ShortcutSheet => "Show keyboard shortcuts",
            DictationHold => "Dictate while the keys are held",
            DictationToggle => "Start or finish dictating",
        }
    }
}

/// Read the semantic disposition of the effective action, including rebindings.
pub(super) fn shortcut_capture_disposition(action: FixedShortcut) -> CaptureDisposition {
    shortcut_declarations()
        .iter()
        .find(|d| d.action == action)
        .map_or(CaptureDisposition::Ordinary, |d| d.capture)
}
