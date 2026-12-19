//! Frozen geometry and shell art for an attended color choice. This leaf has
//! no request, capture, frame or color authority. Its owner supplies the frozen
//! public source below this overlay and arms every Begin/Confirm interaction.

use super::*;
use seeddesk_core::desktop_protocol::PhysicalOutputTarget;
use seeddesk_ui::appearance::skin;

/// Device coordinates are already upright; orientation is recorded evidence, not for re-rotation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EyedropperOutput {
    pub(super) name: String,
    pub(super) logical: Rect,
    pub(super) device_width: i32,
    pub(super) device_height: i32,
    pub(super) scale_percent: u32,
    pub(super) orientation: DisplayOrientation,
    /// Exact broker output custody at acquisition, including unknown monitor
    /// identity. None denotes a source without physical output metadata.
    pub(super) physical: Option<PhysicalOutputTarget>,
}

impl EyedropperOutput {
    fn grid(&self) -> OutputGrid {
        OutputGrid {
            output: self.logical,
            scale_percent: self.scale_percent,
        }
    }

    fn valid(&self) -> bool {
        let scale = i64::from(self.scale_percent);
        !self.name.is_empty()
            && self.name.len() <= 256
            && self.physical.as_ref().is_none_or(|target| {
                target.name == self.name
                    && target.incarnation != 0
                    && target.capability_revision != 0
            })
            && self.device_width > 0
            && self.device_height > 0
            && (MIN_DISPLAY_SCALE_PERCENT..=MAX_DISPLAY_SCALE_PERCENT).contains(&self.scale_percent)
            && safe_logical_rect(self.logical)
            && (i64::from(self.device_width) * 100 + scale / 2) / scale
                == i64::from(self.logical.width)
            && (i64::from(self.device_height) * 100 + scale / 2) / scale
                == i64::from(self.logical.height)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EyedropperTarget {
    pub(super) output: usize,
    pub(super) x: i32,
    pub(super) y: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EyedropperDirection {
    Left,
    Right,
    Up,
    Down,
}

/// The same two controls in both phases. `confirm` begins selection in the
/// question and shares the chosen color in selection. The owner distinguishes
/// those phases and invalidates held gestures when it changes phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EyedropperLayout {
    pub(super) panel: Rect,
    pub(super) cancel: Rect,
    pub(super) confirm: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Eyedropper {
    pub(super) outputs: Vec<EyedropperOutput>,
    pub(super) target: Option<EyedropperTarget>,
    panel_output: usize,
    panel_layout: EyedropperLayout,
}

fn safe_logical_rect(rect: Rect) -> bool {
    rect.width > 0
        && rect.height > 0
        && [
            i64::from(rect.x) - 2,
            i64::from(rect.y) - 2,
            i64::from(rect.x) + i64::from(rect.width) + 2,
            i64::from(rect.y) + i64::from(rect.height) + 2,
        ]
        .into_iter()
        .all(|edge| i32::try_from(edge * i64::from(SCENE_UNITS_PER_PIXEL)).is_ok())
}

impl Eyedropper {
    /// Snapshot at the same boundary as the owner's public source freeze.
    /// Refuse an incomplete inventory or screens too small for complete consent
    /// instructions instead of offering an invisible or clipped approval.
    pub(super) fn freeze(state: &DesktopState) -> Option<Self> {
        Self::freeze_at(state, state.pointer)
    }

    /// The owner can prefer the validated parent window's output without
    /// moving the real pointer or changing the initial sampled pixel. The
    /// anchor affects panel placement only, and is never consulted again.
    pub(super) fn freeze_at(state: &DesktopState, anchor: Point) -> Option<Self> {
        let outputs = Self::snapshot_outputs(state)?;
        let preferred = outputs
            .iter()
            .position(|output| output.logical.contains(anchor))
            .unwrap_or(0);
        let (panel_output, panel_layout) = std::iter::once(preferred)
            .chain(0..outputs.len())
            .find_map(|index| Some((index, panel_layout(outputs.get(index)?.logical)?)))?;
        let mut choice = Self {
            outputs,
            target: None,
            panel_output,
            panel_layout,
        };
        choice.target = choice.pointer_target(state.pointer);
        Some(choice)
    }

    fn snapshot_outputs(state: &DesktopState) -> Option<Vec<EyedropperOutput>> {
        if state.outputs.len() != state.displays.len() {
            return None;
        }
        let mut names = BTreeSet::new();
        let mut outputs = Vec::new();
        for (logical, display) in state.outputs.iter().zip(&state.displays) {
            if display.mirror_of.is_some() || !names.insert(display.name.as_str()) {
                continue;
            }
            let (device_width, device_height) = display
                .orientation
                .size(display.mode.width, display.mode.height);
            let output = EyedropperOutput {
                name: display.name.clone(),
                logical: *logical,
                device_width,
                device_height,
                scale_percent: display.scale_percent,
                orientation: display.orientation,
                physical: display.physical_target(),
            };
            if !output.valid() {
                return None;
            }
            outputs.push(output);
        }
        Some(outputs)
    }

    /// Match the frozen geometry and physical output custody against fresh
    /// inventory. Pointer position and mirror destination resampling never
    /// change the captured source. Same-name/grid reconstruction still expires it.
    pub(super) fn geometry_matches(&self, state: &DesktopState) -> bool {
        Self::snapshot_outputs(state).as_ref() == Some(&self.outputs)
    }

    /// Validate migrated geometry against itself, never against a newer live
    /// output inventory. The owner validates the frozen frame's lifetime.
    pub(super) fn validate(&self) -> bool {
        let mut names = BTreeSet::new();
        !self.outputs.is_empty()
            && self
                .outputs
                .iter()
                .all(|output| output.valid() && names.insert(output.name.as_str()))
            && self.outputs.get(self.panel_output).is_some_and(|output| {
                // A text-size change may invalidate this pending surface, but
                // cannot silently move the buttons under a held pointer.
                panel_layout(output.logical) == Some(self.panel_layout)
            })
            && self.target.is_none_or(|target| self.valid_target(target))
    }

    fn valid_target(&self, target: EyedropperTarget) -> bool {
        self.outputs.get(target.output).is_some_and(|output| {
            (0..output.device_width).contains(&target.x)
                && (0..output.device_height).contains(&target.y)
        })
    }

    pub(super) fn layout(&self) -> EyedropperLayout {
        self.panel_layout
    }

    pub(super) fn selected_output(&self) -> Option<&EyedropperOutput> {
        let target = self.target.filter(|target| self.valid_target(*target))?;
        self.outputs.get(target.output)
    }

    /// Membership precedes rounding and clamping. A rounded rightmost logical
    /// coordinate may reach width; only a point truly inside this source may
    /// select its last pixel. A desktop gap never selects the nearest output.
    pub(super) fn pointer_target(&self, pointer: Point) -> Option<EyedropperTarget> {
        let (index, output) = self
            .outputs
            .iter()
            .enumerate()
            .find(|(_, output)| output.logical.contains(pointer))?;
        let grid = seeddesk_core::scene::OutputGrid {
            rectangle: output.logical,
            device_width: output.device_width,
            device_height: output.device_height,
            scale_percent: output.scale_percent,
        };
        Some(EyedropperTarget {
            output: index,
            x: grid
                .device_pixel_of_logical(pointer.x, output.logical.x)
                .clamp(0, i64::from(output.device_width) - 1) as i32,
            y: grid
                .device_pixel_of_logical(pointer.y, output.logical.y)
                .clamp(0, i64::from(output.device_height) - 1) as i32,
        })
    }

    /// Moving onto the controls keeps the pixel being confirmed. The panel
    /// and its targets never follow the pointer or the selected output.
    pub(super) fn update_pointer(&mut self, pointer: Point) -> bool {
        if self.panel_layout.panel.contains(pointer) {
            return false;
        }
        let target = self.pointer_target(pointer);
        let changed = target != self.target;
        self.target = target;
        changed
    }

    fn initial_target(&self) -> Option<EyedropperTarget> {
        let output = self.outputs.get(self.panel_output)?;
        Some(EyedropperTarget {
            output: self.panel_output,
            x: output.device_width / 2,
            y: output.device_height / 2,
        })
    }

    /// Arrows operate on integers in the frozen upright device grid, without
    /// a trip through whole logical coordinates that would lose pixels.
    pub(super) fn nudge(&mut self, direction: EyedropperDirection) -> bool {
        let Some(mut target) = self.target.or_else(|| self.initial_target()) else {
            return false;
        };
        let Some(output) = self.outputs.get(target.output) else {
            return false;
        };
        match direction {
            EyedropperDirection::Left => target.x = target.x.saturating_sub(1).max(0),
            EyedropperDirection::Right => {
                target.x = target.x.saturating_add(1).min(output.device_width - 1);
            }
            EyedropperDirection::Up => target.y = target.y.saturating_sub(1).max(0),
            EyedropperDirection::Down => {
                target.y = target.y.saturating_add(1).min(output.device_height - 1);
            }
        }
        let changed = self.target != Some(target);
        self.target = Some(target);
        changed
    }

    /// Tab visits each logical source once. Keep the native coordinates where
    /// possible, clamping only to the newly chosen source's own device size.
    pub(super) fn cycle_output(&mut self, backwards: bool) -> bool {
        let Some(mut target) = self.target.or_else(|| self.initial_target()) else {
            return false;
        };
        target.output = if backwards {
            (target.output + self.outputs.len() - 1) % self.outputs.len()
        } else {
            (target.output + 1) % self.outputs.len()
        };
        let output = &self.outputs[target.output];
        target.x = target.x.clamp(0, output.device_width - 1);
        target.y = target.y.clamp(0, output.device_height - 1);
        let changed = self.target != Some(target);
        self.target = Some(target);
        changed
    }

    /// Exact selected device pixel on the shared fine scene grid. A fractional
    /// scale and negative desktop origin do not round it to a logical pixel.
    #[cfg(test)]
    pub(super) fn marker(&self) -> Option<SceneRect> {
        let output = self.selected_output()?;
        let target = self.target?;
        Some(output.grid().device_rect(target.x, target.y, 1, 1))
    }
}

static WORDS: seeddesk_locale::messages::Catalog = seeddesk_locale::messages::Catalog::new(
    "desktop-eyedropper",
    include_str!("eyedropper/en.json"),
    include_str!("eyedropper/de.json"),
)
.with_translations(&[
    ("fr", include_str!("eyedropper/fr.json")),
    ("es", include_str!("eyedropper/es.json")),
    ("pt_BR", include_str!("eyedropper/pt_BR.json")),
    ("it", include_str!("eyedropper/it.json")),
    ("nl", include_str!("eyedropper/nl.json")),
    ("pl", include_str!("eyedropper/pl.json")),
    ("ru", include_str!("eyedropper/ru.json")),
    ("uk", include_str!("eyedropper/uk.json")),
    ("tr", include_str!("eyedropper/tr.json")),
    ("zh_CN", include_str!("eyedropper/zh_CN.json")),
    ("ko", include_str!("eyedropper/ko.json")),
    ("ja", include_str!("eyedropper/ja.json")),
]);

const LANGUAGES: [seeddesk_locale::Language; 2] = [
    seeddesk_locale::Language::English,
    seeddesk_locale::Language::German,
];
const QUESTION_KEYS: [&str; 3] = ["question.intro", "question.freeze", "question.confirm"];
const SELECTING_KEYS: [&str; 3] = ["selecting.point", "selecting.keys", "selecting.confirm"];

/// Caller detail is opaque; only its independently selected heading is owned
/// interface text. The parent retains the complete authenticated origin.
pub(super) enum EyedropperRequester<'a> {
    Identified(&'a str),
    Unidentified(Option<&'a str>),
}

/// Shared with semantic inventory so it describes the panel's actual title.
pub(super) fn eyedropper_title() -> &'static str {
    WORDS.static_text(locale_preferences().language, "title")
}

pub(super) fn eyedropper_confirm_label(selecting: bool) -> &'static str {
    WORDS.static_text(
        locale_preferences().language,
        if selecting { "confirm" } else { "begin" },
    )
}

pub(super) fn eyedropper_cancel_label() -> &'static str {
    WORDS.static_text(locale_preferences().language, "cancel")
}

fn instruction_lines(
    selecting: bool,
    language: seeddesk_locale::Language,
    width: i32,
) -> Vec<String> {
    if selecting {
        SELECTING_KEYS
    } else {
        QUESTION_KEYS
    }
    .into_iter()
    .flat_map(|key| wrapped_words(detail_font(), WORDS.static_text(language, key), width, 64))
    .collect()
}

fn requester_lines(width: i32) -> i32 {
    LANGUAGES
        .into_iter()
        .flat_map(|language| {
            ["requester.identified", "requester.unidentified"].map(|key| {
                wrapped_words(detail_font(), WORDS.static_text(language, key), width, 64).len()
            })
        })
        .max()
        .unwrap_or(1) as i32
}

fn selection_status(choice: &Eyedropper, language: seeddesk_locale::Language) -> String {
    let Some((target, output)) = choice.target.zip(choice.selected_output()) else {
        return WORDS.static_text(language, "target.none").to_owned();
    };
    // Validated output names are at most 256 bytes; the native coordinates
    // are bounded integers. This complete template never receives unbounded
    // caller/provider text, and inserts the output name verbatim once.
    WORDS
        .format(
            language,
            "target.coordinates",
            &[
                ("output", &output.name),
                ("x", &target.x.to_string()),
                ("y", &target.y.to_string()),
            ],
            None,
        )
        .expect("bounded native pixel status")
}

/// Reserve the larger of both phases and languages, so a phase or language
/// change cannot move a control while somebody holds it. A tiny pointer output
/// may still be sampled when the complete panel fits on a different source.
fn panel_layout(output: Rect) -> Option<EyedropperLayout> {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    if !safe_logical_rect(output) {
        return None;
    }
    let width = (output.width - 24).min(560);
    let text_width = width - 24;
    let button_width = (width - 36) / 2;
    let widest_label = LANGUAGES
        .into_iter()
        .flat_map(|language| {
            ["begin", "confirm", "cancel"]
                .map(|key| super::text_width(body_font(), WORDS.static_text(language, key)))
        })
        .max()?;
    let widest_title = LANGUAGES
        .into_iter()
        .map(|language| super::text_width(heading_font(), WORDS.static_text(language, "title")))
        .max()?;
    if button_width < widest_label + 16 || text_width < widest_title.max(120) {
        return None;
    }
    let lines = LANGUAGES
        .into_iter()
        .flat_map(|language| {
            [false, true].map(|selecting| instruction_lines(selecting, language, text_width).len())
        })
        .max()? as i32;
    let button_height = body_font().line_height + 16;
    let height = 24
        + heading_font().line_height
        + 8
        + requester_lines(text_width) * detail_font().line_height
        + detail_font().line_height
        + 12
        + lines * detail_font().line_height
        + 12
        + detail_font().line_height
        + 12
        + button_height
        + 12;
    if height > output.height - 24 {
        return None;
    }
    let panel = Rect {
        x: output.x + (output.width - width) / 2,
        y: output.y + 12,
        width,
        height,
    };
    let cancel = Rect {
        x: panel.x + 12,
        y: panel.bottom() - 12 - button_height,
        width: button_width,
        height: button_height,
    };
    let confirm = Rect {
        x: cancel.right() + 12,
        ..cancel
    };
    Some(EyedropperLayout {
        panel,
        cancel,
        confirm,
    })
}

fn push_marker(elements: &mut Vec<SolidSceneElement>, choice: &Eyedropper) {
    let Some(output) = choice.selected_output() else {
        return;
    };
    let Some(target) = choice.target else {
        return;
    };
    let grid = output.grid();
    // The pointer's adjoining fill/outline pair carries its own contrast on
    // arbitrary public content. Leave the selected pixel itself unobscured.
    for (radius, rgba) in [(2, cursor_fill_rgba()), (1, cursor_outline_rgba())] {
        for (x, y, width, height) in [
            (target.x - radius, target.y - radius, 2 * radius + 1, 1),
            (target.x - radius, target.y + radius, 2 * radius + 1, 1),
            (target.x - radius, target.y - radius, 1, 2 * radius + 1),
            (target.x + radius, target.y - radius, 1, 2 * radius + 1),
            (target.x - 16, target.y - radius + 1, 12, 2 * radius - 1),
            (target.x + 5, target.y - radius + 1, 12, 2 * radius - 1),
            (target.x - radius + 1, target.y - 16, 2 * radius - 1, 12),
            (target.x - radius + 1, target.y + 5, 2 * radius - 1, 12),
        ] {
            let right = (x + width).min(output.device_width);
            let bottom = (y + height).min(output.device_height);
            let x = x.max(0);
            let y = y.max(0);
            if x < right && y < bottom {
                push_scene_rectangle(
                    elements,
                    grid.device_rect(x, y, right - x, bottom - y),
                    rgba,
                );
            }
        }
    }
}

/// Append only to the visible scene, above the owner's frozen public source;
/// never append to a public capture composition. Requester detail is opaque
/// display text and conveys no authority. `pressed` names Cancel(false)/Confirm(true).
pub(super) fn push_eyedropper(
    elements: &mut Vec<SolidSceneElement>,
    choice: &Eyedropper,
    requester: EyedropperRequester<'_>,
    selecting: bool,
    enabled: bool,
    focus_confirm: bool,
    pressed: Option<bool>,
) {
    let Some(output) = choice.outputs.get(choice.panel_output) else {
        return;
    };
    let grid = output.grid();
    let layout = choice.layout();
    let language = locale_preferences().language;
    // The crosshair can move between frozen sources while the buttons
    // stay on one display. Keep the image under it free of theme effects.
    if selecting {
        for source in &choice.outputs {
            shown_text::record_dialog(source.logical, elements.len());
        }
    }
    skin::dialog(
        &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
        &shell_theme(),
        area(layout.panel),
        &panel_look(),
    );
    let x = layout.panel.x + 12;
    let width = layout.panel.width - 24;
    let mut y = layout.panel.y + 12;
    push_text(
        elements,
        grid,
        heading_font(),
        eyedropper_title(),
        x,
        y,
        text_rgba(),
    );
    y += heading_font().line_height + 8;
    let (heading, detail) = match requester {
        EyedropperRequester::Identified(detail) => ("requester.identified", Some(detail)),
        EyedropperRequester::Unidentified(detail) => ("requester.unidentified", detail),
    };
    for (line, text) in wrapped_words(
        detail_font(),
        WORDS.static_text(language, heading),
        width,
        64,
    )
    .into_iter()
    .enumerate()
    {
        push_text(
            elements,
            grid,
            detail_font(),
            &text,
            x,
            y + line as i32 * detail_font().line_height,
            text_rgba(),
        );
    }
    y += requester_lines(width) * detail_font().line_height;
    if let Some(detail) = detail {
        push_text(
            elements,
            grid,
            detail_font(),
            &fitted_text(detail_font(), detail, width),
            x,
            y,
            text_rgba(),
        );
    }
    y += detail_font().line_height + 12;
    for line in instruction_lines(selecting, language, width) {
        push_text(elements, grid, detail_font(), &line, x, y, text_rgba());
        y += detail_font().line_height;
    }
    let status = if selecting {
        selection_status(choice, language)
    } else {
        WORDS.static_text(language, "question.status").to_owned()
    };
    let status_y = layout.cancel.y - 12 - detail_font().line_height;
    push_text(
        elements,
        grid,
        detail_font(),
        &fitted_text(detail_font(), &status, width),
        x,
        status_y,
        text_rgba(),
    );
    for (confirm, rectangle, caption) in [
        (false, layout.cancel, eyedropper_cancel_label()),
        (true, layout.confirm, eyedropper_confirm_label(selecting)),
    ] {
        let active = !confirm || enabled && (!selecting || choice.selected_output().is_some());
        skin::button(
            &mut ScenePainter::solids(elements, grid),
            &shell_theme(),
            area(rectangle),
            &plain_button_look().pressed(ink(panel_edge_rgba())).edge(
                edge_width(),
                ink(if active && focus_confirm == confirm {
                    seed_rgba()
                } else {
                    panel_edge_rgba()
                }),
            ),
            skin::State::REST.pressed(active && pressed == Some(confirm)),
        );
        push_button_label(
            elements,
            grid,
            caption,
            rectangle,
            if active {
                text_rgba()
            } else {
                panel_disabled_rgba()
            },
        );
    }
    // Keyboard movement can reach a source pixel beneath this panel, even
    // though pointer movement over the controls keeps the previous target.
    // Keep that marker above all panel art without changing its hit targets.
    if selecting {
        push_marker(elements, choice);
    }
}

#[cfg(test)]
mod tests;
