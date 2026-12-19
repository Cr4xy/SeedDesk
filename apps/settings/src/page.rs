//! Application-owned page identities, catalog and lazy construction metadata.

use seeddesk_settings_ui::page::TabbedEntry;
pub use seeddesk_settings_ui::page::{focus_at, Page, Preclose, Tab};

/// Every page's identity, in the order the sidebar lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PageId {
    Appearance,
    Fun,
    Accessibility,
    Language,
    Time,
    Account,
    Notifications,
    Clipboard,
    Keyboard,
    Mouse,
    TouchpadGestures,
    Tablet,
    Sound,
    Camera,
    Printers,
    Graphics,
    Network,
    Bluetooth,
    ScreenSharing,
    Startup,
    WindowRules,
    DefaultApplications,
    Dictation,
    Keyrings,
    Fingerprints,
    SecurityKeys,
    Firmware,
    AssetRepositories,
    Installations,
    OwnFiles,
}

impl PageId {
    pub const ALL: [PageId; 30] = [
        PageId::Appearance,
        PageId::Fun,
        PageId::Accessibility,
        PageId::Language,
        PageId::Time,
        PageId::Account,
        PageId::Notifications,
        PageId::Clipboard,
        PageId::Keyboard,
        PageId::Mouse,
        PageId::TouchpadGestures,
        PageId::Tablet,
        PageId::Sound,
        PageId::Camera,
        PageId::Printers,
        PageId::Graphics,
        PageId::Network,
        PageId::Bluetooth,
        PageId::ScreenSharing,
        PageId::Startup,
        PageId::WindowRules,
        PageId::DefaultApplications,
        PageId::Dictation,
        PageId::Keyrings,
        PageId::Fingerprints,
        PageId::SecurityKeys,
        PageId::Firmware,
        PageId::AssetRepositories,
        PageId::Installations,
        PageId::OwnFiles,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }

    /// Keep the entire page trusted when it can grant access, handle
    /// credentials or change which software runs. Include the surrounding
    /// navigation so the page cannot be displaced by another skin.
    pub const fn protected(self) -> bool {
        match self {
            Self::Time
            | Self::Account
            | Self::Clipboard
            | Self::Sound
            | Self::Camera
            | Self::Printers
            | Self::Network
            | Self::Bluetooth
            | Self::ScreenSharing
            | Self::Startup
            | Self::DefaultApplications
            | Self::Dictation
            | Self::Keyrings
            | Self::Fingerprints
            | Self::SecurityKeys
            | Self::Firmware
            | Self::AssetRepositories
            | Self::Installations
            | Self::OwnFiles => true,
            Self::Appearance
            | Self::Fun
            | Self::Accessibility
            | Self::Language
            | Self::Notifications
            | Self::Keyboard
            | Self::Mouse
            | Self::TouchpadGestures
            | Self::Tablet
            | Self::Graphics
            | Self::WindowRules => false,
        }
    }

    pub fn protected_appearance(self) -> Option<seeddesk_ui::appearance::TrustedSurface> {
        self.protected()
            .then(seeddesk_ui::appearance::TrustedSurface::enter)
    }

    /// The mark of the icon set that stands for this page wherever a theme
    /// asks for marks rather than the page's coloured artwork.
    pub const fn mark(self) -> seeddesk_ui::appearance::icon_set::Icon {
        use seeddesk_ui::appearance::icon_set::shell::StatusMark;
        use seeddesk_ui::appearance::icon_set::{Icon, Page};
        Icon::Page(match self {
            // The shell's own bell, which already stands for notifications
            // on the bar.
            PageId::Notifications => return Icon::Status(StatusMark::Bell),
            PageId::Appearance => Page::Appearance,
            PageId::Fun => Page::Fun,
            PageId::Accessibility => Page::Accessibility,
            PageId::Language => Page::Language,
            PageId::Time => Page::Time,
            PageId::Account => Page::Account,
            PageId::Clipboard => Page::Clipboard,
            PageId::Keyboard => Page::Keyboard,
            PageId::Mouse => Page::Mouse,
            PageId::TouchpadGestures => Page::TouchpadGestures,
            PageId::Tablet => Page::Tablet,
            PageId::Sound => Page::Sound,
            PageId::Camera => Page::Camera,
            PageId::Printers => Page::Printers,
            PageId::Graphics => Page::Graphics,
            PageId::Network => Page::Network,
            PageId::Bluetooth => Page::Bluetooth,
            PageId::ScreenSharing => Page::ScreenSharing,
            PageId::Startup => Page::Startup,
            PageId::WindowRules => Page::WindowRules,
            PageId::DefaultApplications => Page::DefaultApplications,
            PageId::Dictation => Page::Dictation,
            PageId::Keyrings => Page::Keyrings,
            PageId::Fingerprints => Page::Fingerprints,
            PageId::SecurityKeys => Page::SecurityKeys,
            PageId::Firmware => Page::Firmware,
            PageId::AssetRepositories => Page::AssetRepositories,
            PageId::Installations => Page::Installations,
            PageId::OwnFiles => Page::OwnFiles,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Group {
    Personal,
    Devices,
    Connections,
    System,
}

impl Group {
    pub fn label(self) -> &'static str {
        match self {
            Group::Personal => crate::localization::text("Personal"),
            Group::Devices => crate::localization::text("Devices"),
            Group::Connections => crate::localization::text("Connections"),
            Group::System => crate::localization::text("System"),
        }
    }
}

/// Sidebar and search metadata read without opening a page; nothing here may start a page's backend
/// (sound server, NetworkManager, BlueZ).
/// settings lists searchable terms matched alongside title and summary.
pub struct Entry {
    pub id: PageId,
    pub group: Group,
    pub title: &'static str,
    /// The name the desktop asks for this page by, when something outside the
    /// window — a bar button, a desktop menu, a warning — leads here.
    pub section: &'static str,
    pub summary: &'static str,
    /// The settings on a page that is one whole. A page made of tabs names
    /// none here: each of its tabs names its own.
    pub settings: &'static [&'static str],
    /// The tabs of a page made of several ([`crate::tabbed`]), in the order
    /// its strip shows them; none for a page that is one whole.
    pub tabs: &'static [Tab],
    pub icon: &'static [u8],
}

impl Entry {
    pub fn tabbed(&self) -> TabbedEntry {
        TabbedEntry {
            title: self.title,
            tabs: self.tabs,
        }
    }

    pub fn display_title(&self) -> &'static str {
        crate::localization::text(self.title)
    }
    pub fn display_summary(&self) -> &'static str {
        crate::localization::text(self.summary)
    }

    pub fn every_setting(&self) -> impl Iterator<Item = &'static str> {
        self.settings
            .iter()
            .chain(self.tabs.iter().flat_map(|tab| tab.settings))
            .copied()
    }
}

pub const CATALOG: [Entry; 30] = [
    Entry {
        id: PageId::Appearance,
        group: Group::Personal,
        title: "Appearance",
        section: "appearance",
        summary: "Backgrounds, accent color and interface text",
        settings: &[
            "Desktop background",
            "Background picture",
            "Wallpaper",
            "Solid color background",
            "How the picture fits the screen",
            "One background on every screen",
            "Lock screen background",
            "Accent color",
            "Color strength and brightness",
            "Fonts",
            "Interface text",
            "Text size",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/appearance.argb"),
    },
    Entry {
        id: PageId::Fun,
        group: Group::Personal,
        title: "Fun",
        section: "fun",
        summary: "Playful extras, just for fun",
        settings: &[
            "Pointer",
            "Swing",
            "Pointer swing",
            "Let the pointer swing",
            "Swinging pointer",
            "Pendulum",
            "Double pendulum",
            "Dangling chain",
            "Feel",
            "Weight",
            "Return force",
            "Air resistance",
            "Gravity",
            "Nod when clicking",
            "Spin when scrolling",
            "Bounce off screen edges",
            "Tail",
            "Segment weight",
            "Segment stiffness",
            "Joint friction",
            "Size in the physics",
            "Falling asleep",
            "Let the pointer fall asleep",
            "Falls asleep after",
            "Dizzy",
            "Let the pointer get dizzy",
            "Comet tail",
            "Let the pointer trail a comet's tail",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/fun.argb"),
    },
    Entry {
        id: PageId::Accessibility,
        group: Group::Personal,
        title: "Accessibility",
        section: "accessibility",
        summary: "Screen reader, magnification, keyboard aids, contrast, motion, screen effects and pointer size",
        settings: &[
            "Screen reader",
            "Read the screen aloud",
            "Orca",
            "Screen magnification",
            "Zoom",
            "Magnifier",
            "Bounce keys",
            "Sticky keys",
            "Slow keys",
            "Mouse keys",
            "Typing",
            "High contrast",
            "Reduce motion",
            "Animations",
            "Screen effects",
            "Scanlines",
            "Pointer size",
            "Cursor size",
            "Larger pointer",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/accessibility.argb"),
    },
    Entry {
        id: PageId::Language,
        group: Group::Personal,
        title: "Language & Region",
        section: "language",
        summary: "Interface language and regional formats",
        settings: &[
            "Interface language",
            "English",
            "German",
            "Region",
            "Regional formats",
            "Date format",
            "Time format",
            "Number format",
            "Currency format",
            "Measurement units",
            "Chinese characters",
            "Traditional Chinese",
            "Japanese",
            "Korean",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/language.argb"),
    },
    Entry {
        id: PageId::Time,
        group: Group::Personal,
        title: "Date & Time",
        section: "time",
        summary: "System clock, time zone and synchronization",
        settings: &[
            "Time zone",
            "Search time zones",
            "Automatic time synchronization",
            "Network time (NTP)",
            "Set the date and time manually",
            "Current time",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/time.argb"),
    },
    Entry {
        id: PageId::Account,
        group: Group::Personal,
        title: "Account",
        section: "account",
        summary: "Your full name, picture and account password",
        settings: &[
            "Full name",
            "Real name",
            "Display name",
            "Account picture",
            "Profile picture",
            "User photo",
            "Avatar",
            "Change password",
            "Account password",
            "Login password",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/account.argb"),
    },
    Entry {
        id: PageId::Notifications,
        group: Group::Personal,
        title: "Notifications",
        section: "notifications",
        summary: "Popups and history for each app, and Do Not Disturb",
        settings: &[
            "Do Not Disturb",
            "App notifications",
            "Alert",
            "History only",
            "Notification popups",
            "Notification history",
            "Turn off an app's notifications",
            "Urgent notifications",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/notifications.argb"),
    },
    Entry {
        id: PageId::Clipboard,
        group: Group::Personal,
        title: "Clipboard",
        section: "clipboard",
        summary: "What you copied, how much of it is kept and the programs never remembered",
        settings: &[
            "Clipboard history",
            "Remember what I copy",
            "Copy",
            "Paste",
            "Super+V",
            "Copies to keep",
            "Never remember copies from",
            "Passwords",
            "Forget all kept copies",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/clipboard.argb"),
    },
    Entry {
        id: PageId::Keyboard,
        group: Group::Devices,
        title: "Keyboard",
        section: "keyboard",
        summary: "Keyboard layouts, typing and shortcuts",
        settings: &[],
        tabs: &[
            Tab {
                title: "Keyboard layouts",
                section: "keyboard",
                settings: &[
                    "Keyboard layouts",
                    "Add a layout",
                    "Layouts in use",
                    "Switch layouts",
                    "Layout switching shortcut",
                    "Typing now",
                ],
            },
            Tab {
                title: "Typing",
                section: "keyboard-typing",
                settings: &["Key repeat", "Repeat delay", "Repeat speed"],
            },
            Tab {
                title: "Desktop shortcuts",
                section: "desktop-shortcuts",
                settings: &[
                    "Desktop shortcuts",
                    "Custom commands",
                    "Add command",
                    "Super+Escape shutdown shortcut",
                    "Ask before shutting down",
                    "Power off immediately",
                ],
            },
            Tab {
                title: "App shortcuts",
                section: "shortcuts",
                settings: &["Application shortcuts", "Global shortcuts", "Push to talk"],
            },
        ],
        icon: include_bytes!("../icons/keyboard.argb"),
    },
    Entry {
        id: PageId::Mouse,
        group: Group::Devices,
        title: "Mouse & Touchpad",
        section: "mouse",
        summary: "Pointer speed, acceleration, buttons and scrolling",
        settings: &[
            "Pointer speed",
            "Pointer acceleration",
            "Primary button",
            "Left-handed mouse",
            "Scroll direction",
            "Natural scrolling",
            "Tap to click",
            "Touchpad while typing",
            "Touchpad",
            "Try it here",
            "Reset this device",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/mouse.argb"),
    },
    Entry {
        id: PageId::TouchpadGestures,
        group: Group::Devices,
        title: "Touchpad gestures",
        section: "touchpad-gestures",
        summary: "What three- and four-finger swipes on the touchpad do",
        settings: &[
            "Use three- and four-finger swipes for the desktop",
            "Swipes",
            "Three-finger swipe",
            "Four-finger swipe",
            "Switch desktops",
            "Window switcher",
            "Restore default",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/touchpad-gestures.argb"),
    },
    Entry {
        id: PageId::Tablet,
        group: Group::Devices,
        title: "Pen & Tablet",
        section: "tablet",
        summary: "Pen tablet output, active area, pressure and buttons",
        settings: &["Pen", "Tablet", "Active area", "Aspect ratio", "Pressure curve", "Pen buttons", "Selected display", "Reset tablet"],
        tabs: &[],
        icon: include_bytes!("../icons/tablet.argb"),
    },
    Entry {
        id: PageId::Sound,
        group: Group::Devices,
        title: "Sound",
        section: "sound",
        summary: "Outputs, inputs, volume and microphones",
        settings: &[
            "Event sounds",
            "Background sounds",
            "Typing sounds",
            "Volume",
            "Mute",
            "Outputs",
            "Speakers",
            "Headphones",
            "Inputs",
            "Microphone",
            "Balance",
            "Connector",
            "Arrangement",
            "Default device",
            "Playing applications",
            "Device controls",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/sound.argb"),
    },
    Entry {
        id: PageId::Camera,
        group: Group::Devices,
        title: "Camera",
        section: "camera",
        summary: "Which apps may use the camera, and which have it open now",
        settings: &[
            "Camera access",
            "Webcam",
            "Allow an app to use the camera",
            "Block an app from the camera",
            "Ask every time",
            "Forget an app's camera choice",
            "Apps using the camera",
            "Stop camera access",
            "Camera privacy",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/camera.argb"),
    },
    Entry {
        id: PageId::Printers,
        group: Group::Devices,
        title: "Printers",
        section: "printers",
        summary: "Add printers, choose print preferences and manage queued jobs",
        settings: &[
            "Add a printer",
            "Discover driverless printers",
            "Default printer",
            "Paper",
            "Sides",
            "Color printing",
            "Copies",
            "Your print jobs",
            "Cancel a print job",
            "Print a test page",
            "Remove a printer",
            "CUPS",
            "IPP",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/printers.argb"),
    },
    Entry {
        id: PageId::Graphics,
        group: Group::Devices,
        title: "Graphics",
        section: "graphics",
        summary: "Which graphics adapter SeedDesk draws with",
        settings: &[
            "Graphics adapter",
            "Power-saving graphics",
            "Integrated graphics",
            "Discrete graphics",
            "Hybrid graphics",
            "GPU",
            "Battery life",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/graphics.argb"),
    },
    Entry {
        id: PageId::Network,
        group: Group::Connections,
        title: "Network",
        section: "network",
        summary: "Wi-Fi, cables, connection details and the desktop's automatic checks",
        settings: &[],
        tabs: &[
            Tab {
                title: "Connections",
                section: "network",
                settings: &[
                    "Wi-Fi",
                    "Join a network",
                    "Wi-Fi passphrase",
                    "Hidden network",
                    "Enterprise Wi-Fi setup",
                    "eduroam",
                    "Cable",
                    "Disconnect",
                    "Forget a network",
                    "IP address",
                    "Gateway",
                    "DNS",
                    "Networking on or off",
                    "Throughput",
                ],
            },
            Tab {
                title: "Network activity",
                section: "network-activity",
                settings: &[
                    "Network activity",
                    "Privacy",
                    "Background network traffic",
                    "Dependency updates",
                    "Rust releases",
                    "Usage polling",
                    "Automatic update checks",
                ],
            },
        ],
        icon: include_bytes!("../icons/network.argb"),
    },
    Entry {
        id: PageId::Bluetooth,
        group: Group::Connections,
        title: "Bluetooth",
        section: "bluetooth",
        summary: "Search for devices, connect and remember them",
        settings: &[
            "Turn Bluetooth on or off",
            "Search for devices",
            "Connect",
            "Disconnect",
            "Remember a device",
            "Forget a device",
            "Remembered devices",
            "Let it connect on its own",
            "Show devices with no name",
            "Headphones",
            "Keyboard",
            "Mouse",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/bluetooth.argb"),
    },
    Entry {
        id: PageId::ScreenSharing,
        group: Group::Connections,
        title: "Screen sharing",
        section: "screen-sharing",
        summary: "Programs allowed to share your screen without asking again",
        settings: &[
            "Remember screen sharing",
            "Game streaming",
            "Sunshine",
            "Forget a remembered program",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/screen-sharing.argb"),
    },
    Entry {
        id: PageId::Startup,
        group: Group::System,
        title: "Startup Applications",
        section: "startup",
        summary: "Which applications start with SeedDesk",
        settings: &[
            "Autostart",
            "Startup entries",
            "Start once across my desktops",
            "Start separately in SeedDesk",
            "Disabled in SeedDesk",
            "Start now",
            "Rescan startup entries",
            "Startup failed",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/startup.argb"),
    },
    Entry {
        id: PageId::WindowRules,
        group: Group::System,
        title: "Window Rules",
        section: "window-rules",
        summary: "Where each program's windows open",
        settings: &[
            "Window rules",
            "Open on desktop",
            "Open on display",
            "Where on the screen",
            "Floating window",
            "Keep above",
            "Snap",
            "Tiling exception",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/window-rules.argb"),
    },
    Entry {
        id: PageId::DefaultApplications,
        group: Group::System,
        title: "Default Applications",
        section: "default-applications",
        summary: "Which programs open web links, email, folders and each kind of file",
        settings: &[
            "Web browser",
            "Email",
            "Mail program",
            "File manager",
            "Default programs",
            "Open with",
            "File types",
            "Address schemes",
            "Links",
            "Go back to the system's choice",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/default-applications.argb"),
    },
    Entry {
        id: PageId::Dictation,
        group: Group::System,
        title: "Dictation",
        section: "dictation",
        summary: "Type by speaking, with speech turned into text on this computer",
        settings: &[
            "Dictation",
            "Use dictation",
            "Language you speak",
            "Speech model",
            "Voice typing",
            "Speech to text",
            "Turn off and delete the speech model",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/dictation.argb"),
    },
    Entry {
        id: PageId::Keyrings,
        group: Group::System,
        title: "Keyrings",
        section: "keyrings",
        summary: "Saved passwords, secrets and the keyrings that hold them",
        settings: &[
            "Saved passwords",
            "Secrets",
            "New item",
            "Attributes",
            "Lock a keyring",
            "Delete a keyring",
            "Default keyring",
            "Secret Service",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/keyrings.argb"),
    },
    Entry {
        id: PageId::Fingerprints,
        group: Group::System,
        title: "Fingerprints",
        section: "fingerprints",
        summary: "The fingerprints your account keeps on this computer's reader",
        settings: &[
            "Fingerprint reader",
            "Enroll a fingerprint",
            "Delete a fingerprint",
            "Fingers",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/fingerprints.argb"),
    },
    Entry {
        id: PageId::SecurityKeys,
        group: Group::System,
        title: "Security Keys",
        section: "security-keys",
        summary: "The security keys your account can unlock this computer with",
        settings: &[
            "Security key",
            "Register a security key",
            "Remove security keys",
            "FIDO2",
            "U2F",
            "YubiKey",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/security-keys.argb"),
    },
    Entry {
        id: PageId::Firmware,
        group: Group::System,
        title: "Firmware",
        section: "firmware",
        summary: "Firmware updates for this computer's devices",
        settings: &[
            "Firmware updates",
            "Check for firmware updates",
            "Update firmware",
            "BIOS update",
            "UEFI update",
            "fwupd",
            "LVFS",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/firmware.argb"),
    },
    Entry {
        id: PageId::AssetRepositories,
        group: Group::System,
        title: "Asset Repositories",
        section: "app-repositories",
        summary: "Git repositories whose apps and themes join SeedDesk's own",
        settings: &[
            "Asset repositories",
            "Themes",
            "Add a repository",
            "Remove a repository",
            "Git",
            "Repository address",
            "Branch",
            "Clone",
            "Fetch",
            "Your own apps",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/asset-repositories.argb"),
    },
    Entry {
        id: PageId::Installations,
        group: Group::System,
        title: "Installations",
        section: "installations",
        summary: "Saved SeedDesk builds that started successfully, ready to load again",
        settings: &[
            "Saved installations",
            "Saved builds",
            "Load a previous build",
            "Rollback",
            "Switch installation",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/installations.argb"),
    },
    Entry {
        id: PageId::OwnFiles,
        group: Group::System,
        title: "Access to SeedDesk's files",
        section: "own-files",
        summary: "Apps you always allow to use SeedDesk's own folders",
        settings: &[
            "Access to SeedDesk's files",
            "Always allow",
            "SeedDesk's own files",
            "Forget kept access",
        ],
        tabs: &[],
        icon: include_bytes!("../icons/own-files.argb"),
    },
];

pub fn entry(id: PageId) -> &'static Entry {
    &CATALOG[id.index()]
}

#[cfg(test)]
mod tests {
    use super::{entry, PageId, CATALOG};

    #[test]
    fn the_catalog_lists_every_page_once_and_in_order() {
        assert_eq!(CATALOG.len(), PageId::ALL.len());
        for (index, id) in PageId::ALL.into_iter().enumerate() {
            assert_eq!(id.index(), index);
            assert_eq!(entry(id).id, id);
        }
    }

    #[test]
    fn every_icon_is_a_whole_square_picture() {
        for page in &CATALOG {
            assert_eq!(page.icon.len(), 64 * 64 * 4, "{}", page.title);
        }
    }

    #[test]
    fn every_page_names_what_a_person_would_search_for() {
        for page in &CATALOG {
            assert!(page.every_setting().next().is_some(), "{}", page.title);
            assert!(!page.summary.is_empty(), "{}", page.title);
            for tab in page.tabs {
                assert!(!tab.settings.is_empty(), "{} → {}", page.title, tab.title);
            }
        }
    }

    #[test]
    fn a_page_made_of_tabs_names_its_settings_in_them_and_opens_on_its_first() {
        for page in CATALOG.iter().filter(|page| !page.tabs.is_empty()) {
            assert!(page.tabs.len() > 1, "{} is one tab", page.title);
            assert!(page.settings.is_empty(), "{}", page.title);
            assert_eq!(page.tabs[0].section, page.section, "{}", page.title);
        }
    }

    #[test]
    fn key_repeat_is_on_the_keyboard_pages_typing_tab() {
        let keyboard = entry(PageId::Keyboard);
        let titles: Vec<_> = keyboard.tabs.iter().map(|tab| tab.title).collect();
        assert_eq!(
            titles,
            [
                "Keyboard layouts",
                "Typing",
                "Desktop shortcuts",
                "App shortcuts"
            ]
        );
        assert_eq!(keyboard.tabs[0].section, keyboard.section);
        assert!(keyboard.tabs[1].settings.contains(&"Key repeat"));
        assert!(keyboard
            .every_setting()
            .any(|setting| setting == "Keyboard layouts"));
    }

    #[test]
    fn network_activity_is_a_tab_of_the_network_page() {
        let network = entry(PageId::Network);
        let titles: Vec<_> = network.tabs.iter().map(|tab| tab.title).collect();
        assert_eq!(titles, ["Connections", "Network activity"]);
        assert_eq!(network.tabs[1].section, "network-activity");
        assert!(network.every_setting().any(|setting| setting == "Wi-Fi"));
        assert!(network
            .every_setting()
            .any(|setting| setting == "Dependency updates"));
        assert!(!CATALOG.iter().any(|page| page.title == "Network activity"));
    }
}
