use super::*;
use anyhow::ensure;

/// The hardware lease is bounded independently of the generation's UI clock.
pub const MAX_DISPLAY_TRIAL_SECONDS: u32 = 30;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum DisplayChange {
    #[default]
    Idle,
    Pending {
        id: u64,
        remaining_millis: u32,
    },
    /// The live configuration was deliberately kept. Its exact durability
    /// receipt is outstanding; it owns no confirmation or ordinary input.
    Saving {
        id: u64,
    },
    Finished {
        id: u64,
        outcome: DisplayChangeOutcome,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayChangeOutcome {
    Kept,
    Reverted,
    Recovered,
    ApplyFailed,
    SaveFailed,
    RecoveryFailed,
}

/// Rebase a rollback onto today's connected hardware. Prefer the previous
/// usable modes and exact geometry, but never ask for a vanished mode or leave
/// a disconnected layout. Newly connected outputs keep their current mode.
pub fn recovery_display_configuration(
    inventory: &[DesktopDisplay],
    previous: &[DisplayConfiguration],
) -> Vec<DisplayConfiguration> {
    // Only restore mirror_of when the source display is still present and independent; always
    // preserve orientation so a recovered display never turns sideways.
    fn restorable_source(
        saved: &DisplayConfiguration,
        inventory: &[DesktopDisplay],
        previous: &[DisplayConfiguration],
    ) -> Option<String> {
        let name = saved.mirror_of.as_ref()?;
        (name != &saved.name
            && inventory.iter().any(|display| &display.name == name)
            && previous
                .iter()
                .find(|old| &old.name == name)
                .is_none_or(|old| old.enabled && old.mirror_of.is_none()))
        .then(|| name.clone())
    }
    let mut recovered = inventory
        .iter()
        .map(|display| {
            let saved = previous.iter().find(|old| old.name == display.name);
            let mode = saved
                .filter(|old| display.modes.contains(&old.mode))
                .map_or(display.mode, |old| old.mode);
            let scale_percent = saved
                .filter(|old| old.mode == mode)
                .map_or(100, |old| old.scale_percent);
            let orientation = saved.map_or_else(DisplayOrientation::default, |old| old.orientation);
            let enabled = saved.is_none_or(|old| old.enabled);
            let mirror_of = enabled
                .then(|| saved.and_then(|saved| restorable_source(saved, inventory, previous)))
                .flatten();
            DisplayConfiguration {
                enabled,
                name: display.name.clone(),
                x: saved.map_or(0, |old| old.x),
                y: saved.map_or(0, |old| old.y),
                mode,
                scale_percent: if oriented_display_size(mode, scale_percent, orientation).is_some()
                {
                    scale_percent
                } else {
                    100
                },
                primary: enabled && saved.is_some_and(|old| old.primary) && mirror_of.is_none(),
                orientation,
                mirror_of,
                adaptive_sync: saved
                    .map_or_else(DisplayAdaptiveSync::default, |old| old.adaptive_sync),
            }
        })
        .collect::<Vec<_>>();
    // Removing the sole enabled output cannot leave connected hardware
    // deliberately dark. Recovery enables one real remaining connector.
    if !recovered.iter().any(|display| display.enabled) {
        if let Some(display) = recovered.first_mut() {
            display.enabled = true;
            display.mirror_of = None;
        }
    }
    // A mirror stands where its source stands, which the source's own recovery
    // may have moved.
    let sources = recovered
        .iter()
        .map(|display| (display.name.clone(), (display.x, display.y)))
        .collect::<BTreeMap<_, _>>();
    for display in &mut recovered {
        if let Some((x, y)) = display
            .mirror_of
            .as_ref()
            .and_then(|name| sources.get(name).copied())
        {
            display.x = x;
            display.y = y;
        }
    }
    let primary = recovered
        .iter()
        .position(|display| display.enabled && display.primary)
        .or_else(|| {
            recovered
                .iter()
                .position(|display| display.enabled && display.mirror_of.is_none())
        })
        .unwrap_or(0);
    for (index, display) in recovered.iter_mut().enumerate() {
        display.primary = index == primary;
    }
    if validate_display_configuration(inventory, &recovered).is_err() {
        // The last resort extends every connector side by side. Mirrors go
        // first: a shared view is a preference, and a readable desktop on each
        // display is what recovery owes the person.
        let mut x = 0;
        for display in &mut recovered {
            display.mirror_of = None;
            if !display.enabled {
                continue;
            }
            if oriented_display_size(display.mode, display.scale_percent, display.orientation)
                .is_none()
            {
                display.scale_percent = 100;
            }
            display.x = x;
            display.y = 0;
            x += oriented_display_size(display.mode, display.scale_percent, display.orientation)
                .map_or(0, |size| size.0);
        }
    }
    recovered
}

/// Maximum scanout modes the broker reports per display. A connector
/// advertising more keeps its highest-ranked modes and its current one.
pub const MAX_DISPLAY_MODES: usize = 64;
/// Render-scale bounds in percent (logical size = scanout / scale); every whole percent in [100,
/// 400] is supported continuously rather than a preset factor ladder.
pub const MIN_DISPLAY_SCALE_PERCENT: u32 = 100;
pub const MAX_DISPLAY_SCALE_PERCENT: u32 = 400;
/// Applies only when scaling > 100%; native 100% scale is always allowed.
pub const MIN_DISPLAY_LOGICAL_WIDTH: i32 = 640;
pub const MIN_DISPLAY_LOGICAL_HEIGHT: i32 = 480;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayMode {
    pub width: i32,
    pub height: i32,
    /// Vertical refresh in millihertz, exactly as the kernel reports it.
    pub refresh_mhz: i32,
}

/// When the person lets a display vary its refresh rate (adaptive sync).
/// `Fullscreen` engages it only while one fullscreen window, or a window
/// declaring game or video content, covers the whole display.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayAdaptiveSync {
    #[default]
    Off,
    Fullscreen,
}

impl DisplayAdaptiveSync {
    #[must_use]
    pub const fn is_off(&self) -> bool {
        matches!(self, Self::Off)
    }
}

/// Refused means an atomic test commit failed and is not retried until display, mode, or config
/// changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayAdaptiveSyncState {
    #[default]
    Inactive,
    Active,
    Refused,
}

impl DisplayAdaptiveSyncState {
    #[must_use]
    pub const fn is_inactive(&self) -> bool {
        matches!(self, Self::Inactive)
    }
}

/// Clockwise orientation of the desktop on a connector's native pixel grid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayOrientation {
    #[default]
    Landscape,
    Portrait,
    Inverted,
    PortraitLeft,
}

impl DisplayOrientation {
    const fn is_landscape(&self) -> bool {
        matches!(self, Self::Landscape)
    }

    #[must_use]
    pub const fn size(self, width: i32, height: i32) -> (i32, i32) {
        match self {
            Self::Landscape | Self::Inverted => (width, height),
            Self::Portrait | Self::PortraitLeft => (height, width),
        }
    }

    /// Native normalized input coordinates into the upright desktop view.
    #[must_use]
    pub fn upright(self, point: Point) -> Point {
        match self {
            Self::Landscape => point,
            Self::Portrait => Point {
                x: point.y,
                y: 1.0 - point.x,
            },
            Self::Inverted => Point {
                x: 1.0 - point.x,
                y: 1.0 - point.y,
            },
            Self::PortraitLeft => Point {
                x: 1.0 - point.y,
                y: point.x,
            },
        }
    }
}

/// Inverse of the renderer's aspect-preserving fit, for devices associated
/// with a physical connector. Contacts in a letterbox do not hit desktop UI.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayInputMapping {
    pub rectangle: Rect,
    pub orientation: DisplayOrientation,
    pub target_width: i32,
    pub target_height: i32,
    pub source_width: i32,
    pub source_height: i32,
}

impl DisplayInputMapping {
    #[must_use]
    pub fn position(self, normalized: Point) -> Option<Point> {
        self.map_position(normalized, false)
    }

    /// Absolute pointers clamp to the picture edge; touch contacts reject letterboxes.
    #[must_use]
    pub fn pointer_position(self, normalized: Point) -> Option<Point> {
        self.map_position(normalized, true)
    }

    fn map_position(self, normalized: Point, clamp: bool) -> Option<Point> {
        if !normalized.x.is_finite()
            || !normalized.y.is_finite()
            || self.source_width <= 0
            || self.source_height <= 0
            || self.target_width <= 0
            || self.target_height <= 0
        {
            return None;
        }
        let upright = self.orientation.upright(normalized);
        let factor = (f64::from(self.target_width) / f64::from(self.source_width))
            .min(f64::from(self.target_height) / f64::from(self.source_height));
        let width = f64::from(self.source_width) * factor;
        let height = f64::from(self.source_height) * factor;
        let x = (upright.x * f64::from(self.target_width)
            - (f64::from(self.target_width) - width) / 2.0)
            / width;
        let y = (upright.y * f64::from(self.target_height)
            - (f64::from(self.target_height) - height) / 2.0)
            / height;
        if !clamp && (!(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y)) {
            return None;
        }
        Some(Point {
            x: f64::from(self.rectangle.x)
                + (x.clamp(0.0, 1.0) * f64::from(self.rectangle.width))
                    .min(f64::from(self.rectangle.width) - 0.001),
            y: f64::from(self.rectangle.y)
                + (y.clamp(0.0, 1.0) * f64::from(self.rectangle.height))
                    .min(f64::from(self.rectangle.height) - 0.001),
        })
    }
}

/// Absent means property was missing on a successful query; failed queries must never report
/// unsupported.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum DisplayHardwareFact<T> {
    Known { value: T },
    Absent,
    QueryFailed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayPropertyRange {
    pub minimum: u64,
    pub maximum: u64,
    pub current: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayPropertyEnum {
    pub current: u64,
    /// Sorted by (value, name).
    pub values: Vec<(u64, String)>,
}

/// Smithay's advertised VRR support and known modeset restriction. This is
/// neither an atomic test nor evidence of working adaptive scanout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayVrrSupport {
    Unsupported,
    Advertised,
    RequiresModeset,
}

/// Raw facts only; max_bpc is a requested upper bound, not actual link depth.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayHardwareCapabilities {
    pub gamma_lut_size: DisplayHardwareFact<u32>,
    pub degamma_lut_size: DisplayHardwareFact<u32>,
    pub ctm: DisplayHardwareFact<bool>,
    pub hdr_output_metadata: DisplayHardwareFact<bool>,
    pub colorspace: DisplayHardwareFact<DisplayPropertyEnum>,
    pub max_bpc: DisplayHardwareFact<DisplayPropertyRange>,
    pub vrr_capable: DisplayHardwareFact<bool>,
    pub vrr: DisplayHardwareFact<DisplayVrrSupport>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case", deny_unknown_fields)]
pub enum DisplayMonitorUnknownReason {
    Missing,
    QueryFailed,
    InvalidLength,
    InvalidHeader,
    InvalidChecksum { block: u8 },
    InvalidManufacturer,
    UnsupportedVersion,
    Virtual,
}

/// Not unique across monitors; always pair with output incarnation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DisplayMonitorIdentity {
    Edid {
        fingerprint: String,
        manufacturer: String,
        product_code: u16,
        serial_number: Option<u32>,
    },
    Unknown {
        reason: DisplayMonitorUnknownReason,
    },
}

impl DisplayMonitorIdentity {
    #[must_use]
    pub fn fingerprint(&self) -> Option<&str> {
        match self {
            Self::Edid { fingerprint, .. } => Some(fingerprint),
            Self::Unknown { .. } => None,
        }
    }

    /// Validate all declared 128-byte blocks before using any identity byte.
    /// Exact length bounds extensions and rejects truncated or trailing data.
    #[must_use]
    pub fn from_edid(edid: &[u8]) -> Self {
        use DisplayMonitorUnknownReason as Reason;
        let unknown = |reason| Self::Unknown { reason };
        if edid.is_empty() {
            return unknown(Reason::Missing);
        }
        if edid.len() < 128 || edid.len() != (usize::from(edid[126]) + 1) * 128 {
            return unknown(Reason::InvalidLength);
        }
        if edid[..8] != [0, 255, 255, 255, 255, 255, 255, 0] {
            return unknown(Reason::InvalidHeader);
        }
        for (block, bytes) in edid.as_chunks::<128>().0.iter().enumerate() {
            if bytes.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte)) != 0 {
                return unknown(Reason::InvalidChecksum { block: block as u8 });
            }
        }
        if edid[18] != 1 || edid[19] > 4 {
            return unknown(Reason::UnsupportedVersion);
        }
        let code = u16::from_be_bytes([edid[8], edid[9]]);
        let letters = [(code >> 10) & 31, (code >> 5) & 31, code & 31];
        if code & 0x8000 != 0 || letters.iter().any(|letter| !(1..=26).contains(letter)) {
            return unknown(Reason::InvalidManufacturer);
        }
        let serial = u32::from_le_bytes(edid[12..16].try_into().expect("four EDID bytes"));
        Self::Edid {
            fingerprint: crate::digest::hex(Sha256::digest(edid)),
            manufacturer: letters
                .into_iter()
                .map(|letter| char::from(b'A' + letter as u8 - 1))
                .collect(),
            product_code: u16::from_le_bytes([edid[10], edid[11]]),
            serial_number: (serial != 0).then_some(serial),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhysicalDisplayInfo {
    /// Monotonic per broker-process output lifetime; bumps on release or reconfiguration even with
    /// same connector/EDID.
    pub incarnation: u64,
    pub capability_revision: u64,
    pub monitor: DisplayMonitorIdentity,
    pub capabilities: DisplayHardwareCapabilities,
}

/// None monitor identity is never a wildcard for a known fingerprint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhysicalOutputTarget {
    pub name: String,
    pub incarnation: u64,
    pub capability_revision: u64,
    pub monitor_fingerprint: Option<String>,
}

impl PhysicalOutputTarget {
    #[must_use]
    pub fn matches_display(&self, display: &DesktopDisplay) -> bool {
        self.incarnation != 0
            && self.capability_revision != 0
            && display.physical_target().as_ref() == Some(self)
    }
}

/// Bounded protocol validation, separate from checking a target against live
/// broker-owned hardware. EDID fingerprints are descriptive, never authority.
pub fn validate_physical_display_info(info: &PhysicalDisplayInfo) -> Result<()> {
    ensure!(
        info.incarnation != 0 && info.capability_revision != 0,
        "physical output revisions must be nonzero"
    );
    if let DisplayMonitorIdentity::Edid {
        fingerprint,
        manufacturer,
        ..
    } = &info.monitor
    {
        ensure!(
            fingerprint.len() == 64
                && fingerprint
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "invalid EDID fingerprint"
        );
        ensure!(
            manufacturer.len() == 3 && manufacturer.bytes().all(|byte| byte.is_ascii_uppercase()),
            "invalid EDID manufacturer"
        );
    }
    if let DisplayHardwareFact::Known { value } = &info.capabilities.max_bpc {
        ensure!(
            value.minimum <= value.current && value.current <= value.maximum,
            "invalid max-bpc property range"
        );
    }
    if let DisplayHardwareFact::Known { value } = &info.capabilities.colorspace {
        ensure!(
            !value.values.is_empty() && value.values.len() <= 256,
            "invalid colorspace enum bounds"
        );
        ensure!(
            value.values.iter().all(|(_, name)| !name.is_empty()
                && name.len() <= 32
                && !name.chars().any(char::is_control)),
            "invalid colorspace enum name"
        );
        ensure!(
            value.values.iter().any(|(raw, _)| *raw == value.current),
            "unknown current colorspace enum"
        );
        ensure!(
            value.values.windows(2).all(|pair| pair[0].0 < pair[1].0),
            "colorspace values must be sorted and unique"
        );
    }
    Ok(())
}

/// Parallel to and same length/order as DesktopState::outputs; read-only hardware state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopDisplay {
    /// Stable connector-derived identity, for example `card0-DP-1`.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical: Option<PhysicalDisplayInfo>,
    /// Prepared/presented physical color, kept separate from hardware facts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_color: Option<OutputColorObservation>,
    /// The modes the broker is willing to drive, highest ranked first.
    pub modes: Vec<DisplayMode>,
    /// The mode currently scanning out; always one of `modes`.
    pub mode: DisplayMode,
    pub scale_percent: u32,
    /// Exactly one display of a non-empty inventory carries this flag.
    pub primary: bool,
    #[serde(default, skip_serializing_if = "DisplayOrientation::is_landscape")]
    pub orientation: DisplayOrientation,
    /// A mirror presents this connected source's complete logical view. It
    /// has no independent client workspace or output global.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_of: Option<String>,
    #[serde(default, skip_serializing_if = "DisplayAdaptiveSync::is_off")]
    pub adaptive_sync: DisplayAdaptiveSync,
    #[serde(default, skip_serializing_if = "DisplayAdaptiveSyncState::is_inactive")]
    pub adaptive_sync_state: DisplayAdaptiveSyncState,
}

impl DesktopDisplay {
    #[must_use]
    pub fn physical_target(&self) -> Option<PhysicalOutputTarget> {
        let physical = self.physical.as_ref()?;
        Some(PhysicalOutputTarget {
            name: self.name.clone(),
            incarnation: physical.incarnation,
            capability_revision: physical.capability_revision,
            monitor_fingerprint: physical.monitor.fingerprint().map(str::to_owned),
        })
    }
}

/// One display's slot in a complete configuration a generation asks the broker
/// to apply. A request always covers every reported display exactly once: a
/// partial configuration cannot state a layout.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayConfiguration {
    pub name: String,
    /// Whether this connected connector should scan out. Disabled connectors
    /// remain in the complete request and inventory, without a desktop slot.
    /// Required on the live wire and in the saved store alike.
    pub enabled: bool,
    /// Desired top-left corner in desktop logical coordinates. Only the
    /// displays' positions relative to each other matter: the accepted layout
    /// is translated so its smallest corner becomes the origin.
    pub x: i32,
    pub y: i32,
    pub mode: DisplayMode,
    pub scale_percent: u32,
    pub primary: bool,
    #[serde(default, skip_serializing_if = "DisplayOrientation::is_landscape")]
    pub orientation: DisplayOrientation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_of: Option<String>,
    #[serde(default, skip_serializing_if = "DisplayAdaptiveSync::is_off")]
    pub adaptive_sync: DisplayAdaptiveSync,
}
/// Whether a render scale is one the broker drives: any whole percent within
/// the bounds. What keeps a scale usable is the logical size it leaves, which
/// `display_logical_size` decides; the scale itself is only bounded.
#[must_use]
pub const fn valid_scale_percent(scale_percent: u32) -> bool {
    scale_percent >= MIN_DISPLAY_SCALE_PERCENT && scale_percent <= MAX_DISPLAY_SCALE_PERCENT
}

/// Logical size of a scanout mode at a render scale, or None if out of bounds or below minimum
/// desktop dimensions. Shared by broker and generation so both derive identical geometry.
#[must_use]
pub fn display_logical_size(mode: DisplayMode, scale_percent: u32) -> Option<(i32, i32)> {
    if !valid_scale_percent(scale_percent)
        || mode.width <= 0
        || mode.height <= 0
        || mode.refresh_mhz <= 0
    {
        return None;
    }
    // Rounded, not truncated, so the logical size matches the one Wayland
    // derives from the same mode and scale for its own clients.
    let scale = i64::from(scale_percent);
    let width = i32::try_from((i64::from(mode.width) * 100 + scale / 2) / scale).ok()?;
    let height = i32::try_from((i64::from(mode.height) * 100 + scale / 2) / scale).ok()?;
    (scale_percent == MIN_DISPLAY_SCALE_PERCENT
        || (width >= MIN_DISPLAY_LOGICAL_WIDTH && height >= MIN_DISPLAY_LOGICAL_HEIGHT))
        .then_some((width, height))
}

/// A usable 640x480 desktop may be turned into 480x640 without changing its
/// scale. The same floor also accommodates natively portrait connector modes.
#[must_use]
pub fn oriented_display_size(
    mode: DisplayMode,
    scale_percent: u32,
    orientation: DisplayOrientation,
) -> Option<(i32, i32)> {
    display_logical_size(mode, scale_percent)
        .or_else(|| {
            display_logical_size(
                DisplayMode {
                    width: mode.height,
                    height: mode.width,
                    ..mode
                },
                scale_percent,
            )
            .map(|(width, height)| (height, width))
        })
        .map(|(width, height)| orientation.size(width, height))
}

/// Enabled displays' logical rectangles in request order, normalized to origin (0, 0); disabled
/// connectors are omitted, returning None on invalid size or coordinate overflow.
#[must_use]
pub fn display_layout(requested: &[DisplayConfiguration]) -> Option<Vec<Rect>> {
    let mut rectangles = Vec::with_capacity(requested.len());
    for display in requested.iter().filter(|display| display.enabled) {
        let source = match &display.mirror_of {
            Some(name) => requested.iter().find(|source| {
                source.enabled && &source.name == name && source.mirror_of.is_none()
            })?,
            None => display,
        };
        let (width, height) =
            oriented_display_size(source.mode, source.scale_percent, source.orientation)?;
        rectangles.push(Rect {
            x: source.x,
            y: source.y,
            width,
            height,
        });
    }
    let origin_x = rectangles.iter().map(|rectangle| rectangle.x).min()?;
    let origin_y = rectangles.iter().map(|rectangle| rectangle.y).min()?;
    for rectangle in &mut rectangles {
        rectangle.x = rectangle.x.checked_sub(origin_x)?;
        rectangle.y = rectangle.y.checked_sub(origin_y)?;
        // The desktop's own bound, not just i32's: the scene grid subdivides
        // every logical coordinate, so a layout that reaches past it could not
        // be drawn.
        if rectangle.x.checked_add(rectangle.width)? > MAX_DESKTOP_COORDINATE
            || rectangle.y.checked_add(rectangle.height)? > MAX_DESKTOP_COORDINATE
        {
            return None;
        }
    }
    Some(rectangles)
}

/// Validates a complete configuration against inventory and returns enabled rectangles in enabled
/// request order. Run by both generation (before offering) and broker (before applying).
pub fn validate_display_configuration(
    inventory: &[DesktopDisplay],
    requested: &[DisplayConfiguration],
) -> Result<Vec<Rect>> {
    for observation in inventory
        .iter()
        .filter_map(|display| display.output_color.as_ref())
    {
        observation.validate()?;
    }
    if inventory.is_empty() {
        bail!("a display configuration needs at least one connected display");
    }
    if requested.len() != inventory.len() {
        bail!(
            "a display configuration must cover all {} connected displays, not {}",
            inventory.len(),
            requested.len()
        );
    }
    for physical in inventory
        .iter()
        .filter_map(|display| display.physical.as_ref())
    {
        validate_physical_display_info(physical)?;
    }
    let mut covered = vec![false; inventory.len()];
    for display in requested {
        let index = inventory
            .iter()
            .position(|known| known.name == display.name)
            .with_context(|| format!("display {:?} is not connected", display.name))?;
        if std::mem::replace(&mut covered[index], true) {
            bail!("display {:?} appears more than once", display.name);
        }
        ensure!(
            display.enabled || (!display.primary && display.mirror_of.is_none()),
            "a disabled display cannot be primary or mirror another display"
        );
        if !inventory[index].modes.contains(&display.mode) {
            bail!(
                "display {:?} does not advertise mode {}x{} at {} mHz",
                display.name,
                display.mode.width,
                display.mode.height,
                display.mode.refresh_mhz
            );
        }
        if !valid_scale_percent(display.scale_percent) {
            bail!(
                "display {:?} requests unsupported render scale {}",
                display.name,
                display.scale_percent
            );
        }
        if oriented_display_size(display.mode, display.scale_percent, display.orientation).is_none()
        {
            bail!(
                "display {:?} renders too small at scale {}",
                display.name,
                display.scale_percent
            );
        }
        if let Some(name) = &display.mirror_of {
            let source = requested
                .iter()
                .find(|source| source.enabled && &source.name == name)
                .context("a mirrored display needs a connected source")?;
            ensure!(
                source.mirror_of.is_none() && source.name != display.name,
                "mirror chains and cycles are not supported"
            );
            ensure!(!display.primary, "a mirrored display cannot be primary");
            ensure!(
                (display.x, display.y) == (source.x, source.y),
                "a mirror must use its source's position"
            );
        }
    }
    ensure!(
        requested.iter().any(|display| display.enabled),
        "a display configuration needs at least one enabled usable display"
    );
    if requested
        .iter()
        .filter(|display| display.enabled && display.primary)
        .count()
        != 1
    {
        bail!("a display configuration must name exactly one primary display");
    }
    let rectangles = display_layout(requested)
        .context("requested display layout escapes the desktop coordinate space")?;
    let independent = requested
        .iter()
        .filter(|display| display.enabled)
        .zip(&rectangles)
        .filter(|(display, _)| display.mirror_of.is_none())
        .map(|(_, rectangle)| *rectangle)
        .collect::<Vec<_>>();
    validate_display_layout(&independent)?;
    Ok(rectangles)
}

/// A layout is usable only when no two displays cover the same desktop pixel
/// and every display touches the rest along a real edge. A gap would strand
/// pointer motion, and an overlap would give one pixel two owners.
pub fn validate_display_layout(rectangles: &[Rect]) -> Result<()> {
    if rectangles.is_empty() {
        return Ok(());
    }
    for (index, rectangle) in rectangles.iter().enumerate() {
        for other in &rectangles[index + 1..] {
            if rectangles_overlap(*rectangle, *other) {
                bail!("requested display layout overlaps two displays");
            }
        }
    }
    let mut reached = vec![false; rectangles.len()];
    let mut frontier = vec![0];
    reached[0] = true;
    while let Some(index) = frontier.pop() {
        for (candidate, rectangle) in rectangles.iter().enumerate() {
            if !reached[candidate] && rectangles_touch(rectangles[index], *rectangle) {
                reached[candidate] = true;
                frontier.push(candidate);
            }
        }
    }
    if !reached.iter().all(|reached| *reached) {
        bail!("requested display layout leaves a display detached from the desktop");
    }
    Ok(())
}

fn rectangles_overlap(left: Rect, right: Rect) -> bool {
    left.x < right.right()
        && right.x < left.right()
        && left.y < right.bottom()
        && right.y < left.bottom()
}

/// Whether two rectangles share a boundary segment of non-zero length.
fn rectangles_touch(left: Rect, right: Rect) -> bool {
    let horizontal_overlap = left.x.max(right.x) < left.right().min(right.right());
    let vertical_overlap = left.y.max(right.y) < left.bottom().min(right.bottom());
    (horizontal_overlap && (left.bottom() == right.y || right.bottom() == left.y))
        || (vertical_overlap && (left.right() == right.x || right.right() == left.x))
}

#[cfg(test)]
pub(super) fn mode(width: i32, height: i32, refresh_mhz: i32) -> DisplayMode {
    DisplayMode {
        width,
        height,
        refresh_mhz,
    }
}

#[cfg(test)]
pub(super) fn display(name: &str, primary: bool) -> DesktopDisplay {
    DesktopDisplay {
        adaptive_sync: Default::default(),
        adaptive_sync_state: Default::default(),
        physical: None,
        output_color: None,
        orientation: Default::default(),
        mirror_of: None,
        name: name.to_owned(),
        modes: vec![mode(1920, 1080, 60_000), mode(1920, 1080, 144_000)],
        mode: mode(1920, 1080, 60_000),
        scale_percent: 100,
        primary,
    }
}

#[cfg(test)]
pub(super) fn configuration(display: &DesktopDisplay, x: i32, y: i32) -> DisplayConfiguration {
    DisplayConfiguration {
        adaptive_sync: Default::default(),
        enabled: true,
        orientation: Default::default(),
        mirror_of: None,
        name: display.name.clone(),
        x,
        y,
        mode: display.mode,
        scale_percent: display.scale_percent,
        primary: display.primary,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_protocol::state::state;

    fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    fn single_mode_display(
        name: &str,
        width: i32,
        height: i32,
        refresh_mhz: i32,
    ) -> DesktopDisplay {
        let m = mode(width, height, refresh_mhz);
        DesktopDisplay {
            modes: vec![m],
            mode: m,
            ..display(name, true)
        }
    }

    fn dual_dp(second_x: i32) -> (Vec<DesktopDisplay>, Vec<DisplayConfiguration>) {
        let inventory = vec![display("card0-DP-1", true), display("card0-DP-2", false)];
        let requested = vec![
            configuration(&inventory[0], 0, 0),
            configuration(&inventory[1], second_x, 0),
        ];
        (inventory, requested)
    }

    #[track_caller]
    fn roundtrip_value<T: Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(
        value: &T,
    ) -> serde_json::Value {
        let encoded = serde_json::to_value(value).unwrap();
        assert_eq!(
            &serde_json::from_value::<T>(encoded.clone()).unwrap(),
            value
        );
        encoded
    }

    #[test]
    fn display_configuration_layout_scale_orientation_and_origin() {
        let single = vec![display("source", true)];
        let mut portrait = vec![configuration(&single[0], 0, 0)];
        portrait[0].orientation = DisplayOrientation::Portrait;
        for (scale, expected) in [(125, (864, 1536)), (200, (540, 960))] {
            portrait[0].scale_percent = scale;
            let layout = validate_display_configuration(&single, &portrait).unwrap();
            assert_eq!((layout[0].width, layout[0].height), expected);
        }
        assert_eq!(
            oriented_display_size(mode(1080, 1920, 60_000), 200, DisplayOrientation::Landscape),
            Some((540, 960))
        );

        let hi_res = vec![single_mode_display("card0-DP-1", 3840, 2160, 60_000)];
        let mut req = vec![configuration(&hi_res[0], 0, 0)];
        for scale in MIN_DISPLAY_SCALE_PERCENT..=MAX_DISPLAY_SCALE_PERCENT {
            req[0].scale_percent = scale;
            assert!(
                validate_display_configuration(&hi_res, &req).is_ok(),
                "scale {scale}"
            );
        }
        for scale in [0, 50, 99, 401, 425, 500] {
            req[0].scale_percent = scale;
            assert!(
                validate_display_configuration(&hi_res, &req).is_err(),
                "scale {scale}"
            );
        }

        let small = vec![single_mode_display("card0-VGA-1", 1024, 768, 60_000)];
        let mut cramped = vec![configuration(&small[0], 0, 0)];
        for (scale, ok) in [(200, false), (160, true), (161, false)] {
            cramped[0].scale_percent = scale;
            assert_eq!(validate_display_configuration(&small, &cramped).is_ok(), ok);
        }

        let tiny = vec![single_mode_display("card0-DSI-1", 480, 320, 60_000)];
        let mut tiny_req = vec![configuration(&tiny[0], 0, 0)];
        assert_eq!(
            validate_display_configuration(&tiny, &tiny_req).unwrap(),
            vec![rect(0, 0, 480, 320)]
        );
        tiny_req[0].scale_percent = 125;
        assert!(validate_display_configuration(&tiny, &tiny_req).is_err());

        let (dual_inv, mut dual_req) = dual_dp(1920);
        for (x, y, ok) in [
            (1920, 0, true),
            (1919, 0, false),
            (1921, 0, false),
            (1920, 1080, false),
            (1920, 1079, true),
        ] {
            dual_req[1].x = x;
            dual_req[1].y = y;
            assert_eq!(
                validate_display_configuration(&dual_inv, &dual_req).is_ok(),
                ok
            );
        }

        let (scaled_inv, mut scaled_req) = dual_dp(960);
        scaled_req[0].scale_percent = 200;
        assert_eq!(
            validate_display_configuration(&scaled_inv, &scaled_req).unwrap(),
            vec![rect(0, 0, 960, 540), rect(960, 0, 1920, 1080)]
        );

        let shifted = vec![
            configuration(&dual_inv[0], -1920, -400),
            configuration(&dual_inv[1], 0, -400),
        ];
        let layout = validate_display_configuration(&dual_inv, &shifted).unwrap();
        assert_eq!(
            (layout[0].x, layout[0].y, layout[1].x, layout[1].y),
            (0, 0, 1920, 0)
        );

        let action = DesktopAction::ConfigureDisplays {
            output_colors: None,
            displays: vec![configuration(&display("card0-DP-1", true), 0, 0)],
            timeout_seconds: 15,
            persistent_state: serde_json::Value::Null,
        };
        let encoded = serde_json::to_string(&action).unwrap();
        assert!(encoded.contains("\"action\":\"configure_displays\""));
        assert_eq!(
            serde_json::from_str::<DesktopAction>(&encoded).unwrap(),
            action
        );
    }

    #[test]
    fn display_configuration_coverage_modes_primary_disabled_and_mirrors() {
        let (inventory, complete) = dual_dp(1920);
        assert!(validate_display_configuration(&inventory, &complete).is_ok());
        assert!(validate_display_configuration(&inventory, &complete[..1]).is_err());
        assert!(validate_display_configuration(
            &inventory,
            &[complete[0].clone(), complete[0].clone()]
        )
        .is_err());
        let mut unknown = complete.clone();
        unknown[1].name = "card0-DP-9".to_owned();
        assert!(validate_display_configuration(&inventory, &unknown).is_err());

        for (p0, p1, ok) in [
            (true, true, false),
            (false, true, true),
            (false, false, false),
        ] {
            let mut req = complete.clone();
            req[0].primary = p0;
            req[1].primary = p1;
            assert_eq!(validate_display_configuration(&inventory, &req).is_ok(), ok);
        }

        let one = vec![display("card0-DP-1", true)];
        let mut mode_req = vec![configuration(&one[0], 0, 0)];
        for (m, ok) in [
            (mode(1920, 1080, 144_000), true),
            (mode(1920, 1080, 143_000), false),
            (mode(3840, 2160, 60_000), false),
        ] {
            mode_req[0].mode = m;
            assert_eq!(validate_display_configuration(&one, &mode_req).is_ok(), ok);
        }

        let dis_inv = vec![display("A", true), display("B", false)];
        let mut dis_req = vec![
            configuration(&dis_inv[0], 0, 0),
            configuration(&dis_inv[1], 9999, 9999),
        ];
        dis_req[1].enabled = false;
        assert_eq!(
            validate_display_configuration(&dis_inv, &dis_req)
                .unwrap()
                .len(),
            1
        );
        dis_req[0].enabled = false;
        dis_req[0].primary = false;
        assert!(validate_display_configuration(&dis_inv, &dis_req).is_err());
        dis_req[1].enabled = true;
        dis_req[1].primary = true;
        assert!(validate_display_configuration(&dis_inv, &dis_req).is_ok());
        dis_req[1].mirror_of = Some("A".into());
        dis_req[1].primary = false;
        assert!(validate_display_configuration(&dis_inv, &dis_req).is_err());

        let configured = configuration(&display("A", true), 0, 0);
        let mut value = serde_json::to_value(&configured).unwrap();
        value.as_object_mut().unwrap().remove("enabled");
        assert!(serde_json::from_value::<DisplayConfiguration>(value).is_err());
        assert_eq!(
            serde_json::from_slice::<DisplayConfiguration>(
                &serde_json::to_vec(&configured).unwrap()
            )
            .unwrap(),
            configured
        );

        let mut mirror_inv = vec![display("source", true), display("projector", false)];
        mirror_inv[1].mode = mode(1280, 1024, 50_000);
        mirror_inv[1].modes = vec![mirror_inv[1].mode];
        let mut mirror_req: Vec<_> = mirror_inv.iter().map(|d| configuration(d, 0, 0)).collect();
        mirror_req[0].scale_percent = 150;
        mirror_req[1].mirror_of = Some("source".to_owned());
        mirror_req[1].scale_percent = 125;
        let rects = validate_display_configuration(&mirror_inv, &mirror_req).unwrap();
        assert_eq!(rects[0], rects[1]);
        assert_eq!((rects[0].width, rects[0].height), (1280, 720));
        mirror_req[1].mirror_of = None;
        assert!(validate_display_configuration(&mirror_inv, &mirror_req).is_err());

        let tri_inv = vec![
            display("source", true),
            display("projector", false),
            display("third", false),
        ];
        let mut tri_req: Vec<_> = tri_inv.iter().map(|d| configuration(d, 0, 0)).collect();
        tri_req[1].mirror_of = Some("source".to_owned());
        tri_req[2].mirror_of = Some("source".to_owned());
        assert!(validate_display_configuration(&tri_inv, &tri_req).is_ok());
        for source in ["missing", "projector", "third"] {
            tri_req[1].mirror_of = Some(source.to_owned());
            assert!(
                validate_display_configuration(&tri_inv, &tri_req).is_err(),
                "accepted {source}"
            );
        }
        tri_req[1].mirror_of = Some("source".to_owned());
        tri_req[0].primary = false;
        tri_req[1].primary = true;
        assert!(validate_display_configuration(&tri_inv, &tri_req).is_err());
    }

    #[test]
    fn display_input_mapping_recovery_and_adaptive_sync() {
        let mapping = DisplayInputMapping {
            rectangle: rect(100, 200, 720, 1280),
            orientation: DisplayOrientation::Portrait,
            target_width: 1080,
            target_height: 1920,
            source_width: 1080,
            source_height: 1920,
        };
        assert_eq!(
            mapping.position(Point { x: 0.75, y: 0.25 }),
            Some(Point { x: 280.0, y: 520.0 })
        );
        let projector = DisplayInputMapping {
            rectangle: rect(0, 0, 1280, 720),
            orientation: DisplayOrientation::Landscape,
            target_width: 1280,
            target_height: 1024,
            source_width: 1920,
            source_height: 1080,
        };
        assert!(projector.position(Point { x: 0.5, y: 0.1 }).is_none());
        assert_eq!(
            projector.pointer_position(Point { x: 0.5, y: 0.1 }),
            Some(Point { x: 640.0, y: 0.0 })
        );
        assert_eq!(
            projector.position(Point { x: 0.5, y: 0.5 }),
            Some(Point { x: 640.0, y: 360.0 })
        );
        assert!(projector
            .position(Point {
                x: f64::NAN,
                y: 0.5
            })
            .is_none());
        for orientation in [
            DisplayOrientation::Landscape,
            DisplayOrientation::Portrait,
            DisplayOrientation::Inverted,
            DisplayOrientation::PortraitLeft,
        ] {
            assert_eq!(
                orientation.upright(Point { x: 0.5, y: 0.5 }),
                Point { x: 0.5, y: 0.5 }
            );
        }

        let inv = [
            display("screen-a", true),
            display("screen-b", false),
            display("screen-c", false),
        ];
        let prev: Vec<_> = inv
            .iter()
            .enumerate()
            .map(|(i, d)| configuration(d, i as i32 * 1920, 0))
            .collect();
        let remaining = vec![inv[0].clone(), inv[2].clone()];
        let recovered = recovery_display_configuration(&remaining, &prev);
        assert_eq!(recovered[1].x, 1920);
        validate_display_configuration(&remaining, &recovered).unwrap();

        let mut single = vec![inv[2].clone()];
        single[0].mode = mode(640, 480, 60_000);
        single[0].modes = vec![single[0].mode];
        let recovered = recovery_display_configuration(&single, &prev);
        assert_eq!(
            (
                recovered[0].mode,
                recovered[0].scale_percent,
                recovered[0].primary
            ),
            (single[0].mode, 100, true)
        );
        validate_display_configuration(&single, &recovered).unwrap();
        assert!(recovery_display_configuration(&[], &prev).is_empty());

        let vert_inv = vec![display("screen-a", false), display("screen-b", true)];
        let mut vert_prev = vec![
            configuration(&vert_inv[0], 0, 0),
            configuration(&vert_inv[1], 0, 540),
        ];
        vert_prev[0].scale_percent = 200;
        vert_prev[0].mode = mode(1920, 1080, 144_000);
        let recovered = recovery_display_configuration(&vert_inv, &vert_prev);
        assert_eq!(recovered, vert_prev);
        validate_display_configuration(&vert_inv, &recovered).unwrap();

        let adaptive_inv = vec![display("A", true)];
        let mut configured = configuration(&adaptive_inv[0], 0, 0);
        assert!(roundtrip_value(&configured).get("adaptive_sync").is_none());
        configured.adaptive_sync = DisplayAdaptiveSync::Fullscreen;
        assert_eq!(roundtrip_value(&configured)["adaptive_sync"], "fullscreen");
        assert_eq!(
            recovery_display_configuration(&adaptive_inv, &[configured])[0].adaptive_sync,
            DisplayAdaptiveSync::Fullscreen
        );
        let mut reported = adaptive_inv[0].clone();
        reported.adaptive_sync_state = DisplayAdaptiveSyncState::Refused;
        assert_eq!(roundtrip_value(&reported)["adaptive_sync_state"], "refused");
    }

    #[test]
    fn display_migration_keeps_inventory_disabled_and_transaction_broker_owned() {
        let mut before = state();
        before.display_change = DisplayChange::Pending {
            id: 9,
            remaining_millis: 1234,
        };
        before.disabled_displays.push(display("B", false));
        validate_migration(&before, &before).unwrap();

        let edits: [fn(&mut DesktopState); 10] = [
            |s| s.display_change = DisplayChange::Idle,
            |s| s.display_change = DisplayChange::Saving { id: 9 },
            |s| {
                s.display_change = DisplayChange::Pending {
                    id: 9,
                    remaining_millis: 15_000,
                }
            },
            |s| {
                s.display_change = DisplayChange::Finished {
                    id: 9,
                    outcome: DisplayChangeOutcome::Kept,
                }
            },
            |s| s.displays[0].name = "card0-HDMI-A-1".to_owned(),
            |s| s.displays[0].scale_percent = 200,
            |s| s.displays[0].mode = mode(1920, 1080, 144_000),
            |s| s.displays[0].primary = false,
            |s| s.displays[0].modes.clear(),
            |s| s.disabled_displays.clear(),
        ];
        for mutate in edits {
            let mut after = before.clone();
            mutate(&mut after);
            assert!(validate_migration(&before, &after).is_err());
        }

        let mut empty_displays = state();
        empty_displays.displays.clear();
        assert!(validate_migration(&empty_displays, &empty_displays).is_err());

        before.disabled_displays[0].name = before.displays[0].name.clone();
        assert!(validate_migration(&before, &before).is_err());
    }
}

#[cfg(test)]
mod physical_tests {
    use super::*;

    fn checksum(bytes: &mut [u8]) {
        bytes[127] = 0u8.wrapping_sub(
            bytes[..127]
                .iter()
                .fold(0u8, |sum, byte| sum.wrapping_add(*byte)),
        );
    }

    fn edid(extensions: u8) -> Vec<u8> {
        let mut bytes = vec![0; (usize::from(extensions) + 1) * 128];
        bytes[..8].copy_from_slice(&[0, 255, 255, 255, 255, 255, 255, 0]);
        bytes[8..10].copy_from_slice(&0x4c2du16.to_be_bytes());
        bytes[10..12].copy_from_slice(&123u16.to_le_bytes());
        bytes[12..16].copy_from_slice(&456u32.to_le_bytes());
        bytes[18] = 1;
        bytes[19] = 4;
        bytes[126] = extensions;
        for block in bytes.as_chunks_mut::<128>().0 {
            checksum(block);
        }
        bytes
    }

    fn edid_with(mutate: impl FnOnce(&mut [u8])) -> Vec<u8> {
        let mut bytes = edid(0);
        mutate(&mut bytes);
        checksum(&mut bytes);
        bytes
    }

    fn unknown(reason: DisplayMonitorUnknownReason) -> DisplayMonitorIdentity {
        DisplayMonitorIdentity::Unknown { reason }
    }

    fn physical() -> PhysicalDisplayInfo {
        PhysicalDisplayInfo {
            incarnation: 8,
            capability_revision: 3,
            monitor: DisplayMonitorIdentity::from_edid(&edid(0)),
            capabilities: DisplayHardwareCapabilities {
                gamma_lut_size: DisplayHardwareFact::Absent,
                degamma_lut_size: DisplayHardwareFact::Absent,
                ctm: DisplayHardwareFact::QueryFailed,
                hdr_output_metadata: DisplayHardwareFact::Absent,
                colorspace: DisplayHardwareFact::Absent,
                max_bpc: DisplayHardwareFact::Known {
                    value: DisplayPropertyRange {
                        minimum: 8,
                        maximum: 12,
                        current: 10,
                    },
                },
                vrr_capable: DisplayHardwareFact::Absent,
                vrr: DisplayHardwareFact::Absent,
            },
        }
    }

    #[test]
    fn physical_edid_identity_and_target_matching() {
        let bytes = edid(1);
        let identity = DisplayMonitorIdentity::from_edid(&bytes);
        assert!(matches!(
            &identity,
            DisplayMonitorIdentity::Edid { manufacturer, product_code: 123, serial_number: Some(456), .. } if manufacturer == "SAM"
        ));
        assert_eq!(identity.fingerprint().unwrap().len(), 64);
        assert_eq!(identity, DisplayMonitorIdentity::from_edid(&bytes));
        let mut changed = bytes.clone();
        changed[128] = 1;
        assert_eq!(
            DisplayMonitorIdentity::from_edid(&changed),
            unknown(DisplayMonitorUnknownReason::InvalidChecksum { block: 1 })
        );
        assert_eq!(
            DisplayMonitorIdentity::from_edid(&bytes[..128]),
            unknown(DisplayMonitorUnknownReason::InvalidLength)
        );
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert_eq!(
            DisplayMonitorIdentity::from_edid(&trailing).fingerprint(),
            None
        );
        checksum(&mut changed[128..]);
        assert_ne!(
            identity.fingerprint(),
            DisplayMonitorIdentity::from_edid(&changed).fingerprint()
        );

        assert_eq!(
            DisplayMonitorIdentity::from_edid(&[]),
            unknown(DisplayMonitorUnknownReason::Missing)
        );
        struct MalformedEdid(fn(&mut [u8]), DisplayMonitorUnknownReason);
        let malformed = [
            MalformedEdid(|b| b[0] = 1, DisplayMonitorUnknownReason::InvalidHeader),
            MalformedEdid(
                |b| {
                    b[8] = 0;
                    b[9] = 0;
                },
                DisplayMonitorUnknownReason::InvalidManufacturer,
            ),
            MalformedEdid(
                |b| b[18] = 2,
                DisplayMonitorUnknownReason::UnsupportedVersion,
            ),
        ];
        for MalformedEdid(mutate, reason) in malformed {
            assert_eq!(
                DisplayMonitorIdentity::from_edid(&edid_with(mutate)),
                unknown(reason)
            );
        }
        assert!(matches!(
            DisplayMonitorIdentity::from_edid(&edid_with(|b| b[12..16].fill(0))),
            DisplayMonitorIdentity::Edid {
                serial_number: None,
                ..
            }
        ));
        assert!(matches!(
            DisplayMonitorIdentity::from_edid(&edid(255)),
            DisplayMonitorIdentity::Edid { .. }
        ));

        let mut disp = display("card0-DP-1", true);
        assert!(disp.physical_target().is_none());
        disp.physical = Some(physical());
        let target = disp.physical_target().unwrap();
        assert!(target.matches_display(&disp));
        for other in [
            PhysicalOutputTarget {
                name: "card0-DP-2".into(),
                ..target.clone()
            },
            PhysicalOutputTarget {
                incarnation: 9,
                ..target.clone()
            },
            PhysicalOutputTarget {
                capability_revision: 4,
                ..target.clone()
            },
            PhysicalOutputTarget {
                monitor_fingerprint: None,
                ..target.clone()
            },
            PhysicalOutputTarget {
                incarnation: 0,
                ..target.clone()
            },
        ] {
            assert!(!other.matches_display(&disp));
        }
        disp.physical.as_mut().unwrap().monitor =
            DisplayMonitorIdentity::from_edid(&edid_with(|b| b[12] += 1));
        assert!(!target.matches_display(&disp));
        disp.physical.as_mut().unwrap().monitor = unknown(DisplayMonitorUnknownReason::Missing);
        assert!(!target.matches_display(&disp));
        assert!(disp.physical_target().unwrap().matches_display(&disp));
    }

    #[test]
    fn physical_metadata_validation_roundtrip_and_migration_ownership() {
        let mut disp = display("card0-DP-1", true);
        let encoded = serde_json::to_value(&disp).unwrap();
        assert!(encoded.get("physical").is_none());
        assert_eq!(disp, serde_json::from_value(encoded).unwrap());
        let info = physical();
        validate_physical_display_info(&info).unwrap();
        disp.physical = Some(info);
        assert_eq!(
            disp,
            serde_json::from_value(serde_json::to_value(&disp).unwrap()).unwrap()
        );

        let invalid: [fn(&mut PhysicalDisplayInfo); 4] = [
            |info| info.capability_revision = 0,
            |info| {
                info.capabilities.max_bpc = DisplayHardwareFact::Known {
                    value: DisplayPropertyRange {
                        minimum: 8,
                        maximum: 12,
                        current: 16,
                    },
                };
            },
            |info| {
                info.capabilities.colorspace = DisplayHardwareFact::Known {
                    value: DisplayPropertyEnum {
                        current: 1,
                        values: vec![(0, "Default".into())],
                    },
                };
            },
            |info| {
                if let DisplayMonitorIdentity::Edid { fingerprint, .. } = &mut info.monitor {
                    fingerprint.push('x');
                }
            },
        ];
        for mutate in invalid {
            let mut info = physical();
            mutate(&mut info);
            assert!(validate_physical_display_info(&info).is_err());
        }

        let mut before = crate::desktop_protocol::state::state();
        before.displays[0].physical = Some(physical());
        validate_migration(&before, &before).unwrap();
        let edits: [fn(&mut PhysicalDisplayInfo); 4] = [
            |info| info.incarnation += 1,
            |info| info.capability_revision += 1,
            |info| info.monitor = unknown(DisplayMonitorUnknownReason::Missing),
            |info| info.capabilities.ctm = DisplayHardwareFact::Absent,
        ];
        for mutate in edits {
            let mut after = before.clone();
            mutate(after.displays[0].physical.as_mut().unwrap());
            assert!(validate_migration(&before, &after).is_err());
        }
    }
}
