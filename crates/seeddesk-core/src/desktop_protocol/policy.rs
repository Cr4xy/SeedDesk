use super::*;

/// Max bytes for the X window manager name; 64 sits well above the longest common name (`Mutter
/// (Muffin)`) while remaining a short name.
pub const MAX_X_WINDOW_MANAGER_NAME_BYTES: usize = 64;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputInterest {
    pub pointer_motion: bool,
    pub pointer_buttons: bool,
    /// Whether pointer-axis frames reach generation policy instead of the Wayland seat; a
    /// pointer-opaque modal scene intercepts them so tools can consume scroll without a dedicated
    /// grab.
    pub pointer_axis: bool,
    /// Opt in to `DesktopEvent::Clock` on each wall-clock second change; omitted when false so
    /// clockless generations pay no wakeup cost.
    pub wall_clock: bool,
    /// Opt in to 1 Hz `DesktopEvent::Frames` events reporting per-display scanout counts from the
    /// broker's page flips; false avoids the delivery cost.
    pub frame_statistics: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopPolicy {
    pub keyboard: KeyboardPolicy,
    pub pointer: PointerPolicy,
    #[serde(default)]
    pub pointer_constraints: PointerConstraintPolicy,
    pub outputs: OutputPolicy,
    /// Sets EWMH `_NET_WM_NAME` on `_NET_SUPPORTING_WM_CHECK` (or leaves the WM's own name when
    /// `None`). X11 apps match this string against hardcoded WM allowlists instead of capability
    /// atoms and treat unknown names as missing capabilities.
    #[serde(default)]
    pub x_window_manager_name: Option<String>,
    /// The USB HID devices this desktop's programs may open for themselves.
    ///
    /// A HID device the machine ships closed is reachable only by root, and a
    /// program of the desktop user's cannot open it however much the person
    /// running it wants to. The broker owns that decision because it is the
    /// only part of SeedDesk that runs privileged, but *which* devices are
    /// worth opening is a question about what this desktop is for, so the
    /// generation names them and the broker widens exactly those.
    ///
    /// Naming products rather than granting `/dev/hidraw*` wholesale is the
    /// whole safety of it: keyboards, mice and wireless receivers are HID
    /// devices too, and a session that opened those to every local program
    /// would be handing out its own keystrokes. Nothing here is granted to a
    /// device that does not answer to one of these identities.
    #[serde(default)]
    pub session_hid_devices: Vec<SessionHidDevice>,
    /// On-demand clipboard media-type conversions run by the broker over selection bytes using
    /// registered programs; empty advertises and spawns nothing.
    #[serde(default)]
    pub clipboard_conversions: Vec<ClipboardConversion>,
    /// Initial clipboard history policy on start or restore; runtime updates go through
    /// `DesktopAction::ConfigureClipboardHistory`.
    #[serde(default)]
    pub clipboard_history: ClipboardHistoryPolicy,
    /// Exact media types whose small payloads need recipient-bound generation
    /// preparation. A declared type fails closed when an endpoint is absent.
    #[serde(default)]
    pub transfer_mediations: Vec<TransferMediationRule>,
}

/// USB vendor/product identity for a HID node desktop programs may open; matched against kernel
/// identity rather than port or `hidraw` number so replugging keeps working.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionHidDevice {
    pub vendor: u16,
    pub product: u16,
}

impl SessionHidDevice {
    /// Parses a kernel uevent `HID_ID=` line into a USB HID identity, returning `None` for other
    /// buses or malformed lines; the broker widens node permissions based on this.
    pub fn from_uevent(uevent: &str) -> Option<Self> {
        let line = uevent
            .lines()
            .find_map(|line| line.strip_prefix("HID_ID="))?;
        let mut fields = line.trim().split(':');
        let bus = u32::from_str_radix(fields.next()?, 16).ok()?;
        let vendor = u16::try_from(u32::from_str_radix(fields.next()?, 16).ok()?).ok()?;
        let product = u16::try_from(u32::from_str_radix(fields.next()?, 16).ok()?).ok()?;
        (bus == 3 && fields.next().is_none()).then_some(Self { vendor, product })
    }
}

impl Default for DesktopPolicy {
    fn default() -> Self {
        Self {
            keyboard: KeyboardPolicy {
                rules: "evdev".to_owned(),
                model: "pc105".to_owned(),
                layout: "us".to_owned(),
                variant: String::new(),
                options: String::new(),
                repeat: KeyRepeatPolicy::Disabled,
            },
            pointer: PointerPolicy::DeviceDefaults,
            pointer_constraints: PointerConstraintPolicy::FocusedWindow,
            outputs: OutputPolicy {
                mode: OutputModePolicy::NativeHighestRefresh,
                layout: OutputLayoutPolicy::Horizontal,
            },
            x_window_manager_name: None,
            session_hid_devices: Vec::new(),
            clipboard_conversions: Vec::new(),
            clipboard_history: ClipboardHistoryPolicy::default(),
            transfer_mediations: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyboardPolicy {
    pub rules: String,
    pub model: String,
    pub layout: String,
    pub variant: String,
    pub options: String,
    /// The schedule announced to every Wayland client and followed by fields
    /// the generation draws itself. Keeping it beside the keymap makes both
    /// parts of the desktop consume one generation-owned declaration.
    pub repeat: KeyRepeatPolicy,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputAccess {
    /// Only the physical seat may answer the current interaction.
    #[serde(default)]
    pub local_only: bool,
    /// Sticky keys: tapping Shift/Ctrl/Alt/Super latches it in the keymap for the next key (tapping
    /// again releases immediately) so both desktop and focused client observe it.
    pub sticky_keys: bool,
    /// Slow keys: suppresses normal key presses from clients and delivers held ones only via
    /// `DesktopAction::DeliverHeldKey` while enabled.
    pub slow_keys: bool,
    /// Mouse keys: intercepts keypad keys from clients and enables
    /// `DesktopAction::MovePointerByKeys` / `PointerButtonByKeys` only while set.
    pub mouse_keys: bool,
    /// Opt in to changed hover facts and owner-confirmed assisted actions.
    /// This grants no physical input serial, activation or permission answer.
    #[serde(default)]
    pub pointer_assistance: bool,
}

/// Max per-axis pointer step in logical pixels for `DesktopAction::MovePointerByKeys`.
pub const MAX_KEYPAD_POINTER_STEP: f64 = 256.0;

/// The keypad's keys, by evdev code: the digits, the point, the four
/// operators and Enter.
pub const KEYPAD_EVDEV_CODES: [u32; 16] = [
    55, 71, 72, 73, 74, 75, 76, 77, 78, 79, 80, 81, 82, 83, 96, 98,
];

/// Exposes `zwp_input_method_v2` and virtual-keyboard globals exclusively to connections matching
/// `application_id` via kernel-verified launch identity.
/// Setting `enabled: false` keeps the engine connected without restarting by withholding text-field
/// activation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputMethodPolicy {
    pub application_id: Option<String>,
    pub enabled: bool,
    /// Env vars injected into launches before their own registry env; used for toolkits (e.g. Qt to
    /// Fcitx5 over D-Bus) that locate the IM via module variables rather than Wayland.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub launch_environment: BTreeMap<String, String>,
}

pub const MAX_INPUT_METHOD_ENVIRONMENT: usize = 8;

pub fn validate_input_method_policy(policy: &InputMethodPolicy) -> Result<()> {
    if let Some(application_id) = &policy.application_id {
        super::applications::validate_identifier(application_id, "input method application")?;
    } else if policy.enabled {
        bail!("an input method cannot be enabled without naming the application that is one");
    } else if !policy.launch_environment.is_empty() {
        bail!("launch variables need the input method they point programs at");
    }
    if policy.launch_environment.len() > MAX_INPUT_METHOD_ENVIRONMENT {
        bail!("an input method gives launches at most {MAX_INPUT_METHOD_ENVIRONMENT} variables");
    }
    // The broker points X11 programs at its own input method itself.
    if policy.launch_environment.contains_key("XMODIFIERS") {
        bail!("XMODIFIERS belongs to the broker");
    }
    super::applications::validate_application_environment(
        &policy
            .launch_environment
            .iter()
            .map(|(name, text)| {
                (
                    name.clone(),
                    super::applications::ApplicationValue::Literal { text: text.clone() },
                )
            })
            .collect(),
    )
}

/// Wayland seat repeat units (initial delay in ms, rate in Hz; `Disabled` announces Wayland rate 0
/// so neither clients nor shell fields repeat).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum KeyRepeatPolicy {
    Disabled,
    Enabled { delay_millis: u32, rate_hz: u32 },
}

/// An enabled key-repeat declaration in the monotonic-clock units a generation
/// uses when it asks the broker for its next wake-up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyRepeatSchedule {
    pub delay_micros: u64,
    pub interval_micros: u64,
}

/// Validates and converts `KeyRepeatPolicy` to microsecond schedules; rejects out-of-range values
/// rather than silently clamping so shell and client repeat rates stay identical.
pub fn key_repeat_schedule(policy: KeyRepeatPolicy) -> Result<Option<KeyRepeatSchedule>> {
    let KeyRepeatPolicy::Enabled {
        delay_millis,
        rate_hz,
    } = policy
    else {
        return Ok(None);
    };
    if rate_hz == 0 {
        bail!("generation enabled key repeat with a zero rate");
    }
    let delay_micros = u64::from(delay_millis) * 1_000;
    let interval_micros = 1_000_000 / u64::from(rate_hz);
    if !(MIN_DESKTOP_WAKE_MICROS..=MAX_DESKTOP_WAKE_MICROS).contains(&delay_micros) {
        bail!(
            "generation key repeat delay {delay_millis} ms falls outside the wake-up range \
             {MIN_DESKTOP_WAKE_MICROS}..={MAX_DESKTOP_WAKE_MICROS} us"
        );
    }
    if !(MIN_DESKTOP_WAKE_MICROS..=MAX_DESKTOP_WAKE_MICROS).contains(&interval_micros) {
        bail!(
            "generation key repeat rate {rate_hz} Hz produces an interval outside the wake-up \
             range {MIN_DESKTOP_WAKE_MICROS}..={MAX_DESKTOP_WAKE_MICROS} us"
        );
    }
    Ok(Some(KeyRepeatSchedule {
        delay_micros,
        interval_micros,
    }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputPolicy {
    pub mode: OutputModePolicy,
    pub layout: OutputLayoutPolicy,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PointerPolicy {
    DeviceDefaults,
    Configured {
        profile: PointerAccelerationProfile,
        speed: f64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerAccelerationProfile {
    Adaptive,
    Flat,
}

/// Governs Wayland pointer lock/confinement over the shared session pointer. Escape remains safe
/// because moving keyboard focus away automatically revokes the constraint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerConstraintPolicy {
    /// No program ever holds the pointer. Programs may still ask; the ask is
    /// simply never granted, which is an answer the protocol already requires
    /// every one of them to be written for.
    Denied,
    /// The program of the window that holds the keyboard may hold the pointer,
    /// for as long as its own window keeps the keyboard and the pointer is
    /// standing on it.
    #[default]
    FocusedWindow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputModePolicy {
    NativeHighestRefresh,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputLayoutPolicy {
    Horizontal,
}
/// Bounds XKB field length (256 B, well above real layouts/options) because
/// `DesktopAction::ConfigureKeyboard` passes runtime values into `libxkbcommon` include resolution.
pub const MAX_XKB_FIELD_BYTES: usize = 256;

/// Shared keyboard validator for both startup manifests and runtime policy reloads so dynamic
/// changes obey the exact same rules.
pub fn validate_keyboard_policy(keyboard: &KeyboardPolicy) -> Result<()> {
    if keyboard.rules.is_empty() || keyboard.model.is_empty() || keyboard.layout.is_empty() {
        bail!("generation must declare explicit XKB rules, model, and layout");
    }
    for (name, value) in [
        ("rules", &keyboard.rules),
        ("model", &keyboard.model),
        ("layout", &keyboard.layout),
        ("variant", &keyboard.variant),
        ("options", &keyboard.options),
    ] {
        if value.contains('\0') || value.contains('\n') {
            bail!("generation XKB {name} contains a forbidden control character");
        }
        if value.len() > MAX_XKB_FIELD_BYTES {
            bail!(
                "generation XKB {name} is {} bytes, above the {MAX_XKB_FIELD_BYTES}-byte limit",
                value.len()
            );
        }
    }
    key_repeat_schedule(keyboard.repeat)?;
    Ok(())
}

pub fn validate_policy(policy: &DesktopPolicy) -> Result<()> {
    validate_keyboard_policy(&policy.keyboard)?;
    if let PointerPolicy::Configured { speed, .. } = policy.pointer {
        if !speed.is_finite() || !(-1.0..=1.0).contains(&speed) {
            bail!("generation pointer speed must be finite and between -1 and 1");
        }
    }
    // Refuse empty, oversized, or string-breaking bytes because this value is written verbatim as
    // an X11 window property.
    if let Some(name) = &policy.x_window_manager_name {
        if name.is_empty() {
            bail!("generation declared an empty X window manager name");
        }
        if name.len() > MAX_X_WINDOW_MANAGER_NAME_BYTES {
            bail!(
                "generation X window manager name is {} bytes, above the \
                 {MAX_X_WINDOW_MANAGER_NAME_BYTES}-byte limit",
                name.len()
            );
        }
        if name.contains(|character: char| character.is_control()) {
            bail!("generation X window manager name contains a control character");
        }
    }
    validate_clipboard_conversions(&policy.clipboard_conversions)?;
    validate_clipboard_history_policy(&policy.clipboard_history)?;
    validate_transfer_mediation_rules(&policy.transfer_mediations)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn policy_hid_keyboard_repeat_pointer_and_xwm_validation() {
        assert_eq!(
            SessionHidDevice::from_uevent(
                "DRIVER=hid-generic\nHID_ID=0003:00001234:00005678\nHID_NAME=Example USB device\n"
            ),
            Some(SessionHidDevice {
                vendor: 0x1234,
                product: 0x5678
            })
        );
        for uevent in [
            "HID_NAME=a device with no identity line\n",
            "HID_ID=\n",
            "HID_ID=0003:00001234\n",
            "HID_ID=0003:00001234:00005678:extra\n",
            "HID_ID=0003:not-a-number:00005678\n",
            "HID_ID=0005:00001234:00005678\n",
            "HID_ID=0003:00011234:00005678\n",
        ] {
            assert_eq!(SessionHidDevice::from_uevent(uevent), None, "{uevent:?}");
        }
        assert!(DesktopPolicy::default().session_hid_devices.is_empty());

        let keyboard = |change: fn(&mut KeyboardPolicy)| {
            let mut kb = DesktopPolicy::default().keyboard;
            change(&mut kb);
            kb
        };
        validate_keyboard_policy(&keyboard(|_| {})).unwrap();
        validate_keyboard_policy(&keyboard(|kb| {
            "de,us".clone_into(&mut kb.layout);
            "nodeadkeys,".clone_into(&mut kb.variant);
            "grp:alt_shift_toggle".clone_into(&mut kb.options);
        }))
        .unwrap();
        validate_keyboard_policy(&keyboard(|kb| kb.options = "a".repeat(MAX_XKB_FIELD_BYTES)))
            .unwrap();
        for mutate in [
            |kb: &mut KeyboardPolicy| kb.layout.clear(),
            |kb: &mut KeyboardPolicy| "de\0us".clone_into(&mut kb.layout),
            |kb: &mut KeyboardPolicy| "de\nus".clone_into(&mut kb.layout),
            |kb: &mut KeyboardPolicy| kb.options = "a".repeat(MAX_XKB_FIELD_BYTES + 1),
        ] {
            assert!(validate_keyboard_policy(&keyboard(mutate)).is_err());
        }

        let mut bad_kb = DesktopPolicy::default();
        bad_kb.keyboard.layout.clear();
        assert!(validate_policy(&bad_kb).is_err());

        let bad_ptr = DesktopPolicy {
            pointer: PointerPolicy::Configured {
                profile: PointerAccelerationProfile::Flat,
                speed: 1.1,
            },
            ..DesktopPolicy::default()
        };
        assert!(validate_policy(&bad_ptr).is_err());

        let named = |name: Option<&str>| DesktopPolicy {
            x_window_manager_name: name.map(str::to_owned),
            ..DesktopPolicy::default()
        };
        for (name, ok) in [
            (None, true),
            (Some("Metacity"), true),
            (Some(""), false),
            (Some("Meta\0city"), false),
            (Some("Meta\ncity"), false),
        ] {
            assert_eq!(validate_policy(&named(name)).is_ok(), ok, "{name:?}");
        }
        assert!(validate_policy(&named(Some(
            &"M".repeat(MAX_X_WINDOW_MANAGER_NAME_BYTES + 1)
        )))
        .is_err());

        let mut older = serde_json::to_value(DesktopPolicy::default()).unwrap();
        older
            .as_object_mut()
            .unwrap()
            .remove("x_window_manager_name")
            .unwrap();
        let loaded: DesktopPolicy = serde_json::from_value(older).unwrap();
        assert_eq!(loaded.x_window_manager_name, None);
        validate_policy(&loaded).unwrap();

        let mut policy = DesktopPolicy::default();
        assert_eq!(policy.keyboard.repeat, KeyRepeatPolicy::Disabled);
        validate_policy(&policy).unwrap();
        policy.keyboard.repeat = KeyRepeatPolicy::Enabled {
            delay_millis: 600,
            rate_hz: 25,
        };
        assert_eq!(
            key_repeat_schedule(policy.keyboard.repeat).unwrap(),
            Some(KeyRepeatSchedule {
                delay_micros: 600_000,
                interval_micros: 40_000
            })
        );
        validate_policy(&policy).unwrap();
        for (delay_millis, rate_hz, ok) in [
            (4, 250, true),
            (60_000, 1, true),
            (600, 0, false),
            (3, 25, false),
            (60_001, 25, false),
            (600, 251, false),
        ] {
            policy.keyboard.repeat = KeyRepeatPolicy::Enabled {
                delay_millis,
                rate_hz,
            };
            assert_eq!(validate_policy(&policy).is_ok(), ok);
        }
    }

    #[test]
    fn policy_input_method_validation_and_wire_form() {
        let policy =
            |application_id: Option<&str>, enabled, variables: &[(&str, &str)]| InputMethodPolicy {
                application_id: application_id.map(str::to_owned),
                enabled,
                launch_environment: variables
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect(),
            };
        validate_input_method_policy(&InputMethodPolicy::default()).unwrap();
        validate_input_method_policy(&policy(Some("input-method"), true, &[])).unwrap();
        validate_input_method_policy(&policy(Some("input-method"), false, &[])).unwrap();
        assert!(validate_input_method_policy(&policy(None, true, &[])).is_err());
        for refused in ["", "Input-Method", "../input", "a\0b", &"a".repeat(65)] {
            assert!(
                validate_input_method_policy(&policy(Some(refused), false, &[])).is_err(),
                "{refused:?}"
            );
        }
        let qt = [
            ("QT_IM_MODULE", "fcitx"),
            ("QT_IM_MODULES", "wayland;fcitx"),
        ];
        validate_input_method_policy(&policy(Some("input-method"), false, &qt)).unwrap();
        assert!(validate_input_method_policy(&policy(None, false, &qt)).is_err());
        for refused in [
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "XMODIFIERS",
            "qt_im_module",
            "",
        ] {
            assert!(
                validate_input_method_policy(&policy(
                    Some("input-method"),
                    false,
                    &[(refused, "x")]
                ))
                .is_err(),
                "{refused:?}"
            );
        }
        assert!(validate_input_method_policy(&policy(
            Some("input-method"),
            false,
            &[("QT_IM_MODULE", "a\0b")]
        ))
        .is_err());
        let many: Vec<_> = (0..=MAX_INPUT_METHOD_ENVIRONMENT)
            .map(|i| (format!("IM_{i}"), "x".to_owned()))
            .collect();
        let many_refs: Vec<_> = many.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert!(
            validate_input_method_policy(&policy(Some("input-method"), false, &many_refs)).is_err()
        );
        assert_eq!(
            serde_json::to_string(&policy(Some("input-method"), false, &[])).unwrap(),
            r#"{"application_id":"input-method","enabled":false}"#
        );
    }
}
