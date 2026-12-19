use super::*;
use seeddesk_core::desktop_protocol::{
    DecorativeOverlay, SceneBackdrop, SceneBox, ScenePresentation, ScenePrimitive,
    MAX_CURSOR_SPANS, MAX_DECORATIVE_OVERLAY_BOXES, MAX_DECORATIVE_OVERLAY_SOLIDS,
};
use seeddesk_shell_paint::primitives::scene_within;
pub(super) use seeddesk_ui::appearance::icon_set::PatchMark;
use seeddesk_ui::appearance::icon_set::{
    ink::Figure as IconFigure, Design as IconDesign, Icon, ProgramMark, Style as IconStyle,
};
use seeddesk_ui::appearance::skin;
use seeddesk_ui::appearance::TrustedSurface;

/// Per-display element cap enforced by validate_migration in desktop_protocol.rs via
/// busiest_display_primitives.
/// High-scale displays can still overflow element or raster-byte budgets with one open panel
/// despite IMAGES rasterization.
pub(super) const SCENE_ELEMENT_BUDGET: usize = MAX_SCENE_ELEMENTS;

/// The largest composition the whole desktop may carry, whatever it is spread
/// over. What one display draws is one cost and what one response weighs is
/// another, so a desktop of many screens is bounded by both.
pub(super) const DESKTOP_SCENE_ELEMENT_BUDGET: usize = MAX_DESKTOP_SCENE_ELEMENTS;

/// One raster placed while the scene is still being built back to front.
/// `solids_behind` records the insertion point in that order; finalization
/// turns it into the front-to-back index the protocol carries.
#[derive(Clone)]
pub(super) struct PendingRasterSceneElement {
    pub(super) solids_behind: usize,
    pub(super) rectangle: SceneRect,
    pub(super) image: Arc<RasterImage>,
    pub(super) pointer_opaque: bool,
    #[cfg(test)]
    pub(super) trusted: bool,
}

impl PendingRasterSceneElement {
    pub(super) fn new(
        solids_behind: usize,
        rectangle: SceneRect,
        image: Arc<RasterImage>,
        pointer_opaque: bool,
    ) -> Self {
        Self {
            solids_behind,
            rectangle,
            image,
            pointer_opaque,
            #[cfg(test)]
            trusted: TrustedSurface::active(),
        }
    }
}

/// Painter-ordered scene lists and whether labels/pictures use cached images. When high display
/// scale overflows
/// the raster-byte budget, surfaces fall back to coverage runs with identical appearance (see
/// SceneDetail::draws_labels_as_images).
pub(super) struct SceneLayers<'a> {
    pub(super) solids: &'a mut Vec<SolidSceneElement>,
    pub(super) rasters: &'a mut Vec<PendingRasterSceneElement>,
    pub(super) images: bool,
}

impl<'a> SceneLayers<'a> {
    pub(super) fn new(
        solids: &'a mut Vec<SolidSceneElement>,
        rasters: &'a mut Vec<PendingRasterSceneElement>,
        images: bool,
    ) -> Self {
        Self {
            solids,
            rasters,
            images,
        }
    }
}

/// High-contrast handling for one protected solid run in [`SceneComposition`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TrustedContrast {
    /// Apply the built-in dark (`TrustedSurface`) high-contrast curves.
    Dark,
    /// Keep built-in light-bar mark colors intact over a light high-contrast
    /// bar so solid marks (such as the warning triangle interior and recording
    /// dot) do not wash out to pale fill shades.
    Keep,
}

/// One protected run of solids below ordinary overlays, in painter order.
#[derive(Clone, Debug)]
pub(super) struct TrustedRun {
    pub(super) range: std::ops::Range<usize>,
    pub(super) contrast: TrustedContrast,
}

impl TrustedRun {
    pub(super) fn dark(range: std::ops::Range<usize>) -> Self {
        Self {
            range,
            contrast: TrustedContrast::Dark,
        }
    }
}

#[derive(Clone)]
pub(super) struct SceneComposition {
    /// Clipped spare slots only. Capture never receives their images.
    pub(super) prints: kinegram::Slots,
    /// Actual controller geometry for this candidate only. Cost/capture
    /// composition must never publish input targets while painting.
    pub(super) dwell_controller: Option<DwellControllerMap>,
    /// Runs of decorative art in painter order. Like placements, these
    /// become front-to-back indices only after all overlays are painted.
    decorations: Vec<[usize; 2]>,
    /// Protected runs below ordinary panels, in painter order. Menus
    /// above them keep their own metrics and high-contrast scheme.
    trusted_runs: Vec<TrustedRun>,
    /// From this point on, every overlay uses the built-in style.
    trusted_from: Option<usize>,
    /// The solids of notices and indicators drawn in the built-in dialog
    /// style — bar notices, sharing indicators, the recording outline, a
    /// hardware key's, the microphone's, the power's, a protected caption —
    /// which say something rather than ask it, in painter order.
    notice_runs: Vec<std::ops::Range<usize>>,
    /// Whether a host portal prompt (consent, picker, print dialog) is present: enables private
    /// input,
    /// unlike sharing indicators and notices in the same built-in style which leave pointer play
    /// active.
    private_overlay: bool,
    /// Only passive status marks and their captions use the trusted style.
    status_only: bool,
    pub(super) elements: Vec<SolidSceneElement>,
    pub(super) rasters: Vec<PendingRasterSceneElement>,
    /// The shaped boxes and backdrops the skins handed the broker, in
    /// painter order, all of them below every element above
    /// ([`ScenePainter`]).
    pub(super) primitives: Vec<ScenePrimitive>,
    /// The boxes and backdrops the skins placed among `elements`.
    pub(super) placements: Placements,
    /// Whether the skins may place anything among `elements`: not over a
    /// picture the broker is holding, where it draws no primitive.
    pub(super) placing: bool,
    pub(super) drawn: shown_text::DrawnText,
    /// Active bar microphone notice slots per display, in painter order, for
    /// copying onto the foreground after colours are final.
    microphone_slots: Vec<(usize, MicrophoneSlot)>,
    /// Solids laid by `push_output_veils` while an appearance transition
    /// settles, in painter order.
    output_veils: Option<std::ops::Range<usize>>,
}

impl SceneComposition {
    /// Keep host protection active through all later overlays whenever any portal prompt or sharing
    /// indicator was painted.
    /// Following the visible layer (including wallpaper previews) avoids duplicating portal
    /// admission and suspension rules.
    fn overlay_portals(
        &mut self,
        state: &DesktopState,
        detail: SceneDetail,
        protect_controls: bool,
    ) -> Option<TrustedSurface> {
        let trusted = TrustedSurface::enter();
        let start = self.elements.len();
        let mut prompts = start;
        let mut preview = None;
        self.overlay_layers(detail.draws_labels_as_images(), |layers| {
            if !curtain_modal_active(state, &generation_state(state))
                && !program_question_veiled(state)
            {
                push_portal_indicators(layers, state);
            }
            prompts = layers.solids.len();
            push_portal_shell(layers, state);
            preview = portal_wallpaper::preview_raster(state, layers.solids.len(), detail);
        });
        if prompts > start {
            self.notice_runs.push(start..prompts);
        }
        let veil_drawn = self.elements[start..]
            .iter()
            .any(|element| element.rgba == portal_veil_rgba());
        debug_assert!(
            !veil_drawn || program_question_veiled(state),
            "every caller of portal_veil_rgba() must be listed in program_question_veiled"
        );
        let has_preview = preview.is_some();
        self.rasters.extend(preview);
        let generation = generation_state(state);
        if displays_on(state, &generation) && program_question_veiled(state) {
            self.overlay_layers(detail.draws_labels_as_images(), |layers| {
                push_portal_indicators(layers, state);
                push_camera_awareness(layers, state);
            });
        }
        if protect_controls || self.elements.len() != start || has_preview {
            self.status_only = false;
            self.trusted_from.get_or_insert(start);
        }
        if protect_controls || self.elements.len() != prompts || has_preview {
            self.private_overlay = true;
        }
        self.trusted_from.map(|_| trusted)
    }

    pub(super) fn apply_contrast(&mut self) {
        let split = self.trusted_from.unwrap_or(self.elements.len());
        let (ordinary, protected) = self.elements.split_at_mut(split);
        let mut cursor = 0;
        for run in &self.trusted_runs {
            apply_solid_contrast(&mut ordinary[cursor..run.range.start]);
            match run.contrast {
                TrustedContrast::Dark => {
                    let _trusted = TrustedSurface::enter();
                    apply_solid_contrast(&mut ordinary[run.range.clone()]);
                }
                TrustedContrast::Keep => {}
            }
            cursor = run.range.end;
        }
        apply_solid_contrast(&mut ordinary[cursor..]);
        if !protected.is_empty() {
            let _trusted = TrustedSurface::enter();
            apply_solid_contrast(protected);
        }
    }

    fn shows_dialog(&self) -> bool {
        shown_text::drawn_dialogs(&self.drawn).next().is_some()
    }

    /// Whether a dialog that asks something stands in this composition: any
    /// dialog plate but a notice's.
    fn shows_private_dialog(&self) -> bool {
        shown_text::drawn_dialog_solids(&self.drawn)
            .any(|solids| !self.notice_runs.iter().any(|run| run.contains(&solids)))
    }

    pub(super) fn boxes_as_protocol(&self) -> Vec<SceneBox> {
        self.placements
            .boxes
            .iter()
            .rev()
            .map(|placed| SceneBox {
                solid_elements_before: (self.elements.len() - placed.behind) as u32,
                value: placed.value.clone(),
                clip: placed.clip.clone(),
            })
            .collect()
    }

    pub(super) fn backdrops_as_protocol(&self) -> Vec<SceneBackdrop> {
        self.placements
            .backdrops
            .iter()
            .rev()
            .map(|placed| SceneBackdrop {
                solid_elements_before: (self.elements.len() - placed.behind) as u32,
                value: placed.value.clone(),
                clip: placed.clip.clone(),
            })
            .collect()
    }

    /// The runs presented apart among `elements`, front to back, each naming
    /// its solids in the front-to-back list the broker is handed.
    pub(super) fn presentations_as_protocol(&self) -> Vec<ScenePresentation> {
        let solids = self.elements.len();
        self.placements
            .presentations
            .iter()
            .rev()
            .map(|run| ScenePresentation {
                solid_elements: [(solids - run.to) as u32, (solids - run.from) as u32],
                ..run.value.clone()
            })
            .collect()
    }

    /// Paints `push` over this composition once it is composed, its skins
    /// placing boxes and backdrops among the art already here as they would
    /// have while it was composed.
    pub(super) fn overlay(&mut self, push: impl FnOnce(&mut Vec<SolidSceneElement>)) {
        self.paint_overlay(|elements, drawn| shown_text::recording_into(drawn, || push(elements)));
    }

    pub(super) fn overlay_layers(&mut self, images: bool, push: impl FnOnce(&mut SceneLayers<'_>)) {
        let sink = self
            .placing
            .then(|| PlacementSink::resume(&self.elements, std::mem::take(&mut self.placements)));
        let elements = &mut self.elements;
        let rasters = &mut self.rasters;
        let drawn = &mut self.drawn;
        shown_text::recording_into(drawn, || {
            push(&mut SceneLayers::new(elements, rasters, images));
        });
        if let Some(sink) = sink {
            self.placements = sink.close();
        }
    }

    fn paint_overlay(
        &mut self,
        paint: impl FnOnce(&mut Vec<SolidSceneElement>, &mut shown_text::DrawnText),
    ) {
        let sink = self
            .placing
            .then(|| PlacementSink::resume(&self.elements, std::mem::take(&mut self.placements)));
        paint(&mut self.elements, &mut self.drawn);
        if let Some(sink) = sink {
            self.placements = sink.close();
        }
    }

    /// Keep decorative text out of the selectable lines and control
    /// anchors. Each placed box owns an ordering marker in this same run.
    fn decorate(&mut self, push: impl FnOnce(&mut Vec<SolidSceneElement>)) {
        let start = self.elements.len();
        self.paint_overlay(|elements, _| push(elements));
        let end = self.elements.len();
        if start != end {
            for solid in &mut self.elements[start..] {
                solid.pointer_opaque = false;
            }
            self.decorations.push([start, end]);
        }
    }

    /// Paints built-in non-interactive overlay art (such as the typing streak
    /// counter) excluded from selectable text, pointer hit-testing, capture
    /// scenes, and external-theme decoration masking.
    fn built_in_overlay(&mut self, push: impl FnOnce(&mut Vec<SolidSceneElement>)) {
        let start = self.elements.len();
        self.paint_overlay(|elements, _| push(elements));
        for solid in &mut self.elements[start..] {
            solid.pointer_opaque = false;
        }
    }

    pub(super) fn len(&self) -> usize {
        self.elements.len() + self.rasters.len()
    }

    pub(super) fn raster_bytes(&self) -> usize {
        self.rasters
            .iter()
            .try_fold(0_usize, |total, raster| {
                total.checked_add(raster.image.pixels.len())
            })
            .unwrap_or(usize::MAX)
    }

    pub(super) fn rasters_as_protocol(&self) -> Vec<RasterSceneElement> {
        rasters_as_protocol(self.elements.len(), &self.rasters)
    }

    #[cfg(test)]
    pub(super) fn trusted_elements(&self) -> SceneTrusted {
        let count = self.elements.len();
        let solids = (0..count)
            .map(|front| {
                let painter = count - 1 - front;
                self.trusted_from.is_some_and(|from| painter >= from)
                    || self
                        .trusted_runs
                        .iter()
                        .any(|run| run.range.contains(&painter))
            })
            .collect();
        let rasters = self
            .rasters
            .iter()
            .rev()
            .map(|raster| raster.trusted)
            .collect();
        SceneTrusted { solids, rasters }
    }

    pub(super) fn finalized(self) -> (Vec<SolidSceneElement>, Vec<RasterSceneElement>) {
        finalize_scene_layers(self.elements, &self.rasters)
    }
}

pub(super) fn apply_solid_contrast(solids: &mut [SolidSceneElement]) {
    let edge = i64::from(2 * SCENE_UNITS_PER_PIXEL);
    let scheme = seeddesk_ui::appearance::scheme();
    for element in solids {
        let ink = seeddesk_ui::appearance::Ink::of_box(
            i64::from(element.rectangle.width),
            i64::from(element.rectangle.height),
            edge,
        );
        element.rgba =
            seeddesk_ui::appearance::contrasted_premultiplied_in(element.rgba, ink, scheme);
    }
}

fn rasters_as_protocol(
    solids: usize,
    rasters: &[PendingRasterSceneElement],
) -> Vec<RasterSceneElement> {
    rasters
        .iter()
        .rev()
        .map(|raster| RasterSceneElement {
            solid_elements_before: u32::try_from(solids - raster.solids_behind)
                .expect("a scene is bounded well below 4G solid elements"),
            rectangle: raster.rectangle,
            image: Arc::clone(&raster.image),
            pointer_opaque: raster.pointer_opaque,
        })
        .collect()
}

pub(super) fn finalize_scene_layers(
    mut elements: Vec<SolidSceneElement>,
    rasters: &[PendingRasterSceneElement],
) -> (Vec<SolidSceneElement>, Vec<RasterSceneElement>) {
    let rasters = rasters_as_protocol(elements.len(), rasters);
    elements.reverse();
    (elements, rasters)
}

/// Returns whether visible and capture compositions satisfy per-display element, raster, and
/// single-message
/// protocol budgets (SceneCost::fits), driving the detail ladder walk.
#[cfg(test)]
pub(super) fn composition_fits(
    scene: &SceneComposition,
    capture_scene: &SceneComposition,
    background: &[SolidSceneElement],
    outputs: &[Rect],
) -> bool {
    SceneCost::of(scene, capture_scene, background, outputs).fits()
}

/// Step on the detail ladder: shedding SceneLevel reduces all costs, whereas disabling images
/// trades raster bytes
/// for many more solid elements and only relieves raster-bound overflows (see SceneRungs::below).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct SceneDetail {
    pub(super) level: SceneLevel,
    images: bool,
}

/// Degradation order (cheapest loss first): bar readings (non-interactive, repeated), Start-menu
/// program pictures
/// (costliest, row names remain), notification bodies (summary/center remain), entry names, all
/// other text, then sprout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SceneLevel {
    Full,
    /// Everything except the bars' clock and frame-rate readings.
    Readings,
    /// Also without the picture the Start menu draws beside each of its rows.
    Controls,
    /// Drops notification card body/sender (keeping summary, buttons, icon, close). Added because
    /// multiple urgent cards
    /// at high scale cost as much coverage text as a Start menu and would otherwise force dropping
    /// all labels.
    Notices,
    /// Drops desktop-entry and Start-menu list names (the largest text at high scale) while keeping
    /// bar, field,
    /// and heading labels so navigation anchors stay readable.
    Entries,
    /// The sprout alone, on a display whose labels overflow the budget.
    Mark,
    /// Solid shapes alone, on one that overflows even the sprout.
    Solids,
}

impl SceneLevel {
    const fn lower(self) -> Option<Self> {
        match self {
            Self::Full => Some(Self::Readings),
            Self::Readings => Some(Self::Controls),
            Self::Controls => Some(Self::Notices),
            Self::Notices => Some(Self::Entries),
            Self::Entries => Some(Self::Mark),
            Self::Mark => Some(Self::Solids),
            Self::Solids => None,
        }
    }
}

impl SceneDetail {
    /// Everything, with the busiest surfaces' labels drawn as images: the
    /// rung the walk starts at, and the one a composition with no budget at
    /// all would be drawn at.
    pub(super) const IMAGES: Self = Self::of(SceneLevel::Full, true);
    /// Everything, all of it drawn out of coverage runs.
    pub(super) const FULL: Self = Self::of(SceneLevel::Full, false);
    #[cfg(test)]
    pub(super) const READINGS: Self = Self::of(SceneLevel::Readings, false);
    pub(super) const CONTROLS: Self = Self::of(SceneLevel::Controls, false);
    pub(super) const ENTRIES: Self = Self::of(SceneLevel::Entries, false);
    #[cfg(test)]
    pub(super) const MARK: Self = Self::of(SceneLevel::Mark, false);
    pub(super) const SOLIDS: Self = Self::of(SceneLevel::Solids, false);

    pub(super) const fn of(level: SceneLevel, images: bool) -> Self {
        Self {
            level,
            images: images && !matches!(level, SceneLevel::Mark | SceneLevel::Solids),
        }
    }

    pub(super) const fn draws_controls(self) -> bool {
        !matches!(self.level, SceneLevel::Mark | SceneLevel::Solids)
    }

    /// Whether a bar reading — one that reports rather than names a control —
    /// is drawn.
    pub(super) const fn draws_readings(self) -> bool {
        matches!(self.level, SceneLevel::Full)
    }

    /// Whether the name under a desktop entry's icon, and the name in one
    /// Start menu row, are drawn.
    pub(super) const fn draws_entry_names(self) -> bool {
        matches!(
            self.level,
            SceneLevel::Full | SceneLevel::Readings | SceneLevel::Controls | SceneLevel::Notices
        )
    }

    /// Whether a notification card draws its body and the line naming its
    /// sender ([`SceneLevel::Notices`]).
    pub(super) const fn draws_notice_bodies(self) -> bool {
        matches!(
            self.level,
            SceneLevel::Full | SceneLevel::Readings | SceneLevel::Controls
        )
    }

    /// Draws frequently repainted surfaces (Start menu list, warning window, lock forecast card,
    /// opened notification) as textured quads
    /// instead of ~1000-rect coverage runs per item. Disabled when high display scale exceeds
    /// decoded raster-byte limits.
    pub(super) const fn draws_labels_as_images(self) -> bool {
        self.images
    }

    /// Gates Start-menu program icons and descriptions (recomposed per pointer motion, costliest
    /// per-row runs).
    /// Kept separate from Readings so shedding bar readings does not wipe menu icons.
    pub(super) const fn draws_program_detail(self) -> bool {
        matches!(self.level, SceneLevel::Full | SceneLevel::Readings)
    }

    pub(super) const fn draws_mark(self) -> bool {
        !matches!(self.level, SceneLevel::Solids)
    }

    /// Whether stepping to this level sheds solid elements (relieving element-bound overflow).
    /// Declarative surface-drawing
    /// contract enforced by the_start_menu_over_three_crash_cards_keeps_its_text_at_a_high_scale.
    const fn sheds_elements(self) -> bool {
        match self.level {
            // The bar draws every label as an image at every level.
            SceneLevel::Readings => false,
            // A listed program's picture is an image where labels are.
            SceneLevel::Controls => !self.images,
            // A notification card's text, the desktop entries' names and the
            // sprout are coverage runs at every level.
            SceneLevel::Full
            | SceneLevel::Notices
            | SceneLevel::Entries
            | SceneLevel::Mark
            | SceneLevel::Solids => true,
        }
    }

    /// Whether what this level gives up includes images — so whether stepping
    /// down to it can relieve a composition over a raster bound.
    const fn sheds_rasters(self) -> bool {
        match self.level {
            // The bar's readings, and with them every bar label.
            SceneLevel::Readings | SceneLevel::Mark => true,
            // The Start menu's pictures and names, where labels are images.
            SceneLevel::Controls | SceneLevel::Entries => self.images,
            SceneLevel::Full | SceneLevel::Notices | SceneLevel::Solids => false,
        }
    }
}

impl std::fmt::Debug for SceneDetail {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:?}", self.level)?;
        if self.images {
            formatter.write_str("+images")?;
        }
        Ok(())
    }
}

/// Standing vs moving detail rungs: broker-presented moving surfaces use standing detail, while
/// fallback coverage-run
/// surfaces shed detail (after MovingChrome sheds glow/effects) before standing shell loses labels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SceneRungs {
    pub(super) standing: SceneDetail,
    pub(super) moving: SceneDetail,
    pub(super) chrome: MovingChrome,
}

/// Detail for moved-solid window chrome (MovingChromeScope): drops pixel-by-pixel glow first
/// (costliest), then
/// solid-splitting window effect. Broker-drawn chrome is identical across all levels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MovingChrome {
    Whole,
    WithoutGlow,
    Plain,
}

impl MovingChrome {
    pub(super) const fn glows(self) -> bool {
        matches!(self, Self::Whole)
    }

    pub(super) const fn takes_effect(self) -> bool {
        matches!(self, Self::Whole | Self::WithoutGlow)
    }

    const fn lower(self) -> Option<Self> {
        match self {
            Self::Whole => Some(Self::WithoutGlow),
            Self::WithoutGlow => Some(Self::Plain),
            Self::Plain => None,
        }
    }
}

/// What of a composition was drawn on its way, as moved solids or presented
/// apart: what decides which rungs change anything ([`SceneRungs::below`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Moving {
    pub(super) surfaces: bool,
    pub(super) chrome: bool,
}

impl Moving {
    fn last_drawn() -> Self {
        Self {
            surfaces: surfaces_in_motion(),
            chrome: moving_chrome_was_drawn(),
        }
    }
}

impl SceneRungs {
    pub(super) const TOP: Self = Self::at(SceneDetail::IMAGES, SceneDetail::IMAGES);

    const fn at(standing: SceneDetail, moving: SceneDetail) -> Self {
        Self {
            standing,
            moving,
            chrome: MovingChrome::Whole,
        }
    }

    const fn with(self, standing: SceneDetail, moving: SceneDetail) -> Self {
        Self {
            chrome: self.chrome,
            ..Self::at(standing, moving)
        }
    }

    #[cfg(test)]
    pub(super) const fn both(detail: SceneDetail) -> Self {
        Self::at(detail, detail)
    }

    /// Next lighter rung for the refusing bound: drops images only on raster overflow (disabling
    /// images on element overflow adds ~12k elements
    /// at 200% scale and would otherwise strip all labels). Skips non-shedding/inactive rungs;
    /// sheds MovingChrome, then moving surfaces, then standing shell.
    pub(super) fn below(self, cost: SceneCost, moving: Moving) -> Option<Self> {
        if moving.chrome && !cost.elements_fit() {
            if let Some(chrome) = self.chrome.lower() {
                return Some(Self { chrome, ..self });
            }
        }
        if moving.surfaces && !cost.elements_fit() {
            let moving = match self.moving.level {
                SceneLevel::Full | SceneLevel::Readings => Some(SceneDetail::CONTROLS),
                SceneLevel::Controls | SceneLevel::Notices => Some(SceneDetail::ENTRIES),
                SceneLevel::Entries | SceneLevel::Mark => Some(SceneDetail::SOLIDS),
                SceneLevel::Solids => None,
            };
            if let Some(moving) = moving {
                return Some(self.with(self.standing, moving));
            }
        }
        let standing = self.standing;
        if standing.images && !cost.rasters_fit() {
            return Some(self.with(SceneDetail::of(standing.level, false), SceneDetail::SOLIDS));
        }
        let mut level = standing.level;
        loop {
            level = level.lower()?;
            let lower = SceneDetail::of(level, standing.images);
            if (!cost.elements_fit() && lower.sheds_elements())
                || (!cost.rasters_fit() && lower.sheds_rasters())
            {
                return Some(self.with(lower, SceneDetail::SOLIDS));
            }
        }
    }
}

#[cfg(test)]
#[derive(Clone, Debug, Default)]
pub(super) struct SceneTrusted {
    pub(super) solids: Vec<bool>,
    pub(super) rasters: Vec<bool>,
}

#[cfg(test)]
const MAX_RECORDED_SCENE_TRUSTED: usize = 16;

#[cfg(test)]
thread_local! {
    static COMPOSED_RUNGS: std::cell::Cell<Option<SceneRungs>> =
        const { std::cell::Cell::new(None) };
    /// Front-to-back trusted-surface flags for recent compositions, keyed by
    /// `scene_id`, so style-gallery captures know which elements were drawn
    /// under `TrustedSurface`.
    static SCENE_TRUSTED: RefCell<VecDeque<(u64, SceneTrusted)>> =
        const { RefCell::new(VecDeque::new()) };
}

#[cfg(test)]
pub(super) fn composed_rungs() -> Option<SceneRungs> {
    COMPOSED_RUNGS.with(std::cell::Cell::get)
}

#[cfg(test)]
fn record_scene_trusted(scene_id: u64, trusted: SceneTrusted) {
    SCENE_TRUSTED.with(|recorded| {
        let mut recorded = recorded.borrow_mut();
        recorded.retain(|(id, _)| *id != scene_id);
        if recorded.len() >= MAX_RECORDED_SCENE_TRUSTED {
            recorded.pop_front();
        }
        recorded.push_back((scene_id, trusted));
    });
}

#[cfg(test)]
pub(super) fn scene_trusted(scene_id: u64) -> Option<SceneTrusted> {
    SCENE_TRUSTED.with(|recorded| {
        recorded
            .borrow()
            .iter()
            .rev()
            .find(|(id, _)| *id == scene_id)
            .map(|(_, trusted)| trusted.clone())
    })
}

#[cfg(test)]
pub(super) fn scene_trusted_or(
    scene_id: u64,
    fallback: (Vec<bool>, Vec<bool>),
) -> (Vec<bool>, Vec<bool>) {
    scene_trusted(scene_id).map_or(fallback, |t| (t.solids, t.rasters))
}

/// Write or retire the `.trusted-mask` sidecar beside a style-gallery PNG.
#[cfg(test)]
pub(super) fn keep_trusted_mask(
    png_path: &std::path::Path,
    width: usize,
    height: usize,
    trusted: &[u8],
) {
    let mask_path = seeddesk_ui::appearance::theme::probe::trusted_mask_path(png_path);
    match seeddesk_ui::appearance::theme::probe::encode_trusted_mask(
        u32::try_from(width).expect("gallery width fits u32"),
        u32::try_from(height).expect("gallery height fits u32"),
        trusted,
    ) {
        Some(mask) => seeddesk_atomic_file::write(&mask_path, mask).unwrap(),
        None => {
            let _ = std::fs::remove_file(&mask_path);
        }
    }
}

/// Scene composition contract: composes back-to-front and reverses once; never drops click targets
/// across detail
/// levels so the shell stays operable; settles all time-based animations so idle scenes emit no
/// wake-up.
#[derive(Clone)]
struct SceneRefreshKey {
    protocol_rev: u64,
    generation_policy_version: u64,
    persistent_version: u64,
    appearance_snapshot: seeddesk_ui::appearance::Snapshot,
    theme: Arc<seeddesk_ui::appearance::theme::Theme>,
    theme_hint: seeddesk_core::desktop_protocol::ActiveThemeHint,
    installed_x_cursor_theme: Option<String>,
    gtk_theme_name: String,
    theme_fonts_active: Option<String>,
    theme_fonts_serial: i32,
    locale: seeddesk_locale::Preferences,
    color_profile_revision: u64,
    status_readings: StatusReadings,
    keyboard_tray: (bool, bool),
    warnings: Arc<Vec<Warning>>,
    tray: Rc<Vec<PublishedIcon>>,
    desktop_dir: Option<DesktopDirectorySnapshot>,
    pointer: ScenePointerInputs,
}

#[derive(Clone, PartialEq, Eq)]
struct ScenePointerInputs {
    grid: OutputGrid,
    resize_zone: Option<ResizeEdges>,
    title_bar_hit: Option<(u64, Option<TitleControl>)>,
    desktop_tile: Option<DesktopTile>,
    shown_text_cursor: Option<PointerCursor>,
    exact_pointer: Option<(u64, u64)>,
}

struct LastSceneRefresh {
    key: SceneRefreshKey,
    scene_id: u64,
    capture_scene_id: u64,
    background_id: u64,
    cursor: Vec<CursorSpan>,
    cursor_effects: super::private_state::CursorEffects,
    cursor_presentation: CursorPresentation,
    foreground: Vec<SolidSceneElement>,
    decorative_overlay: DecorativeOverlay,
    had_non_idle_wake: bool,
}

thread_local! {
    static LAST_SCENE_REFRESH: RefCell<Option<LastSceneRefresh>> = const { RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    static SCENE_REFRESH_RUNS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static SCENE_REFRESH_SKIPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static SCENE_REFRESH_MISS_REASON: std::cell::Cell<&'static str> =
        const { std::cell::Cell::new("none") };
}

pub(super) fn invalidate_scene_refresh_cache() {
    LAST_SCENE_REFRESH.with(|last| *last.borrow_mut() = None);
}

#[cfg(test)]
pub(super) fn reset_scene_refresh_counters() {
    SCENE_REFRESH_RUNS.with(|runs| runs.set(0));
    SCENE_REFRESH_SKIPS.with(|skips| skips.set(0));
    SCENE_REFRESH_MISS_REASON.with(|reason| reason.set("none"));
}

#[cfg(test)]
pub(super) fn scene_refresh_runs() -> u64 {
    SCENE_REFRESH_RUNS.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(super) fn scene_refresh_skips() -> u64 {
    SCENE_REFRESH_SKIPS.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(super) fn last_scene_refresh_miss_reason() -> &'static str {
    SCENE_REFRESH_MISS_REASON.with(std::cell::Cell::get)
}

fn pointer_in_any_bar_or_strip(state: &DesktopState) -> bool {
    shell_outputs(state).into_iter().any(|output| {
        output.shows_bar()
            && (bar_rect(output).contains(state.pointer)
                || window_strip(output).is_some_and(|strip| {
                    window_strip_hitbox(output.edge, strip).contains(state.pointer)
                }))
    })
}

fn scene_pointer_inputs(state: &mut DesktopState) -> ScenePointerInputs {
    let grid = OutputGrid::under(state, state.pointer);
    let resize_zone = active_resize_zone(state);
    let title_bar_hit = title_bar_at(state);
    let desktop_tile = if desktop_directory_empty() || pointer_on_a_window(state) {
        None
    } else {
        desktop_tile_at(state)
    };
    let shown_text_cursor = shown_text::cursor(state);
    let needs_exact = resize_zone.is_some()
        || (title_bar_hit.is_some() && !generation_state(state).tab_groups.is_empty())
        || pointer_in_any_bar_or_strip(state)
        || puppet::watching(state);
    let exact_pointer =
        needs_exact.then_some((state.pointer.x.to_bits(), state.pointer.y.to_bits()));
    ScenePointerInputs {
        grid,
        resize_zone,
        title_bar_hit,
        desktop_tile,
        shown_text_cursor,
        exact_pointer,
    }
}

fn scene_precondition_blocker(state: &DesktopState) -> Option<&'static str> {
    if state.generation_state.is_null() {
        return Some("generation_state_null");
    }
    if state.scene_id == 0 {
        return Some("scene_id_zero");
    }
    if state.active_drag.is_some() {
        return Some("active_drag");
    }
    if !state.open_path_links.is_empty() {
        return Some("open_path_links");
    }
    if seeddesk_ui::appearance::settling() {
        return Some("appearance_settling");
    }
    if shown_text::holding()
        || shown_text::has_active_selection()
        || shown_text::open_copy_menu(state).is_some()
    {
        return Some("shown_text");
    }
    if tray_changed() || tray_moving() || tray_menu_state().is_some() {
        return Some("tray");
    }
    if notifications::events_pending() {
        return Some("notifications_pending");
    }
    if backgrounds_preparing(false) || backgrounds_preparing(true) {
        return Some("backgrounds_preparing");
    }
    if bar_settle_wait().is_some()
        || menu_catalog_settle_wait().is_some()
        || notification_settle_wait().is_some()
        || consent_settle_wait(state).is_some()
        || portal_question_settle_wait(state).is_some()
    {
        return Some("settle_wait");
    }
    if motion_wake().is_some()
        || surfaces_in_motion()
        || !super::window_bend::retained_bends_snapshot().is_empty()
        || active_sweep_snapshot().is_some()
        || session_scene_active(state)
        || has_active_reactions()
        || particles::has_active_or_pending()
        || typing_sparks_active()
        || pointer_flair_active()
    {
        return Some("motion_or_effect");
    }
    if cursor_growth(state) != 0 || cursor_growth_wake(state).is_some() {
        return Some("cursor_growth");
    }
    if visible_autoscroll(state).is_some() {
        return Some("autoscroll");
    }
    if idle_lock_needs_settle(state) {
        return Some("idle_lock_needs_settle");
    }
    if power_has_active_timer(state) {
        return Some("power_timer");
    }
    if direct_input_has_owner()
        || SHELL_BUTTONS.with(|buttons| buttons.borrow().armed().is_some())
        || BAR_BUTTON_PRESS.with(|press| press.borrow().is_some())
        || prompt_pointer_gesture_armed()
    {
        return Some("direct_input_or_button");
    }
    if slow_keys_waiting() || mouse_keys_active() || held_key().is_some() || grant_hold_active() {
        return Some("input_aid_or_hold_wake");
    }
    if appearance_wake_pending()
        || autostart_wake_pending(state)
        || transfer_mediation_wake_pending()
        || trash_helper_wake_pending(state)
        || switcher_snapshot_pending()
        || portal_indicators_active()
    {
        return Some("async_or_portal_wake");
    }
    if desktop_rename().is_some() {
        return Some("desktop_rename");
    }
    if camera_awareness_overlay_visible(state)
        || display_confirmation_visible(state)
        || capture_indicator(state).is_some()
    {
        return Some("overlay_indicator");
    }
    if !retained_scene::can_reuse_last_emitted(state) {
        return Some("retained_scene_not_reusable");
    }
    let persistent = persistent_state(state);
    if persistent.dwell.on {
        return Some("dwell");
    }
    if persistent.zoom.on && state.appearance.zoom_anchor.is_none() {
        return Some("zoom_follows_pointer");
    }
    let generation = generation_state(state);
    if generation.locked() || generation.authentication.is_some() {
        return Some("locked_or_auth");
    }
    if generation.menu_output.is_some()
        || generation.window_menu.is_some()
        || generation.desktop_menu.is_some()
        || generation.bar_menu.is_some()
        || generation.status_menu.is_some()
        || generation.notification_center.is_some()
        || !generation.notifications.popups.is_empty()
    {
        return Some("menu_or_notifications");
    }
    if generation.calendar.is_some()
        || generation.time_settings.is_some()
        || generation.settings.is_some()
        || generation.volume.is_some()
        || generation.feedback.is_some()
        || generation.warning_window.is_some()
        || generation.switcher.is_some()
    {
        return Some("open_panel");
    }
    if generation.shutdown.is_some()
        || generation.cancel_restored_shutdown.is_some()
        || !generation.closing.is_empty()
        || generation.bar_open.is_some()
        || generation.peek.is_some()
        || generation.float.is_some()
        || generation.task_drag_hover.is_some()
        || generation.drag.is_some()
        || generation.pending_drag.is_some()
        || generation.resize.is_some()
        || generation.bar_drag.is_some()
    {
        return Some("gesture_or_shutdown");
    }
    if generation.snip.is_some()
        || generation.portal_color.is_some()
        || generation.portal_picker.is_some()
        || generation.portal_print.is_some()
        || !generation.portal_print_completions.is_empty()
        || generation.portal_file_chooser.is_some()
        || generation.portal_wallpaper.is_some()
        || questions_waiting(&generation)
        || !generation.portal_sessions.is_empty()
        || generation.widget_picker.is_some()
        || generation.autoscroll.is_some()
        || !generation.media_warnings.is_empty()
        || generation.ui_inventory.is_some()
        || !generation.launches.waiting.is_empty()
        || !generation.foreground_launches.is_empty()
        || automatic_display_wake_pending(state)
        || application_shortcuts_wake_pending(state)
        || generation.onscreen_keyboard_visible
        || !generation.attention_windows.is_empty()
        || !generation.attention_flash.is_empty()
        || !generation.window_recovery.windows.is_empty()
    {
        return Some("portal_or_transient");
    }
    None
}

impl SceneRefreshKey {
    fn capture(state: &mut DesktopState, status_readings: StatusReadings) -> Self {
        let appearance_snapshot = seeddesk_ui::appearance::current();
        let theme = seeddesk_ui::appearance::theme::current();
        let theme_hint = retained_scene::active_theme_hint(
            &theme,
            appearance_snapshot.preferences.high_contrast,
            appearance_snapshot.preferences.reduced_motion,
        );
        let theme_fonts_active = crate::appearance::theme_fonts::active();
        let theme_fonts_serial =
            crate::appearance::theme_fonts::serial(theme_fonts_active.as_deref());
        let pointer = scene_pointer_inputs(state);
        Self {
            protocol_rev: state.scene_protocol_revision(),
            generation_policy_version: state.generation_state.policy_version(),
            persistent_version: state.persistent_state.version(),
            appearance_snapshot,
            theme,
            theme_hint,
            installed_x_cursor_theme: installed_x_cursor_theme(),
            gtk_theme_name: crate::appearance::gtk_theme::active_name(),
            theme_fonts_active,
            theme_fonts_serial,
            locale: locale_preferences(),
            color_profile_revision: color_profile_revision(),
            status_readings,
            keyboard_tray: keyboard_tray_state(),
            warnings: current_warnings_arc(),
            tray: current_tray_rc(),
            desktop_dir: desktop_directory_snapshot(),
            pointer,
        }
    }

    fn mismatch_reason(
        &self,
        state: &mut DesktopState,
        status_readings: &StatusReadings,
    ) -> Option<&'static str> {
        if self.protocol_rev != state.scene_protocol_revision() {
            return Some("key:protocol_rev");
        }
        if self.generation_policy_version != state.generation_state.policy_version() {
            return Some("key:generation_policy_version");
        }
        if self.persistent_version != state.persistent_state.version() {
            return Some("key:persistent_version");
        }
        if self.color_profile_revision != color_profile_revision() {
            return Some("key:color_profile_revision");
        }
        if self.keyboard_tray != keyboard_tray_state() {
            return Some("key:keyboard_tray");
        }
        if !Arc::ptr_eq(&self.warnings, &current_warnings_arc()) {
            return Some("key:warnings");
        }
        if !Rc::ptr_eq(&self.tray, &current_tray_rc()) {
            return Some("key:tray");
        }
        if self.desktop_dir != desktop_directory_snapshot() {
            return Some("key:desktop_dir");
        }
        if self.status_readings != *status_readings {
            return Some("key:status_readings");
        }
        if self.locale != locale_preferences() {
            return Some("key:locale");
        }
        let theme = seeddesk_ui::appearance::theme::current();
        if !Arc::ptr_eq(&self.theme, &theme) {
            return Some("key:theme");
        }
        let appearance_snapshot = seeddesk_ui::appearance::current();
        if self.appearance_snapshot != appearance_snapshot {
            return Some("key:appearance_snapshot");
        }
        let theme_hint = retained_scene::active_theme_hint(
            &theme,
            appearance_snapshot.preferences.high_contrast,
            appearance_snapshot.preferences.reduced_motion,
        );
        if self.theme_hint != theme_hint {
            return Some("key:theme_hint");
        }
        let theme_fonts_active = crate::appearance::theme_fonts::active();
        let theme_fonts_serial =
            crate::appearance::theme_fonts::serial(theme_fonts_active.as_deref());
        if self.theme_fonts_active != theme_fonts_active
            || self.theme_fonts_serial != theme_fonts_serial
        {
            return Some("key:theme_fonts");
        }
        if self.gtk_theme_name != crate::appearance::gtk_theme::active_name() {
            return Some("key:gtk_theme_name");
        }
        if self.installed_x_cursor_theme != installed_x_cursor_theme() {
            return Some("key:installed_x_cursor_theme");
        }
        if self.pointer != scene_pointer_inputs(state) {
            return Some("key:pointer");
        }
        None
    }
}

/// Refreshes the scene for a broker request whose broker-held compositions are
/// named by `held`, skipping full recomposition when no scene-feeding input
/// changed since the previous settled refresh.
pub(super) fn refresh_scene_for_request(state: &mut DesktopState, held: HeldComposition) {
    refresh_scene_inner(state, Some(held));
}

pub(super) fn refresh_scene(state: &mut DesktopState) {
    refresh_scene_inner(state, None);
}

fn refresh_scene_inner(state: &mut DesktopState, held: Option<HeldComposition>) {
    synchronize_desktop_grid(state);
    let miss_reason: &'static str = if let Some(blocker) = scene_precondition_blocker(state) {
        blocker
    } else if let Some(status_readings) = status_readings_settled() {
        let skip_result = LAST_SCENE_REFRESH.with(|cell| {
            let borrow = cell.borrow();
            let Some(last) = borrow.as_ref() else {
                return Err("no_last_scene_refresh");
            };
            if last.had_non_idle_wake {
                return Err("had_non_idle_wake");
            }
            let compositions_valid = state.scene_id == last.scene_id
                && state.capture_scene_id == last.capture_scene_id
                && state.background_id == last.background_id
                && match held {
                    None => !state.scene.is_empty() || !state.scene_rasters.is_empty(),
                    Some(held) => {
                        (!state.scene.is_empty() || !state.scene_rasters.is_empty())
                            || (state.scene_id == held.scene
                                && state.capture_scene_id == held.capture_scene
                                && state.background_id == held.background
                                && remembered_compositions_match(held))
                    }
                };
            if !compositions_valid {
                return Err("compositions_invalid");
            }
            if let Some(reason) = last.key.mismatch_reason(state, &status_readings) {
                return Err(reason);
            }
            state.apply_skipped_scene_outputs(
                &last.cursor,
                &last.cursor_effects,
                last.cursor_presentation,
                &last.foreground,
                &last.decorative_overlay,
                idle_lock_wake(state),
            );
            schedule_power_wake(state);
            Ok(())
        });
        match skip_result {
            Ok(()) => {
                #[cfg(test)]
                SCENE_REFRESH_SKIPS.with(|skips| skips.set(skips.get() + 1));
                return;
            }
            Err(reason) => reason,
        }
    } else {
        "status_not_settled"
    };
    #[cfg(test)]
    SCENE_REFRESH_MISS_REASON.with(|reason| reason.set(miss_reason));
    let _ = miss_reason;
    #[cfg(test)]
    SCENE_REFRESH_RUNS.with(|runs| runs.set(runs.get() + 1));
    synchronize_bar_projections(state);
    synchronize_window_menu(state);
    synchronize_tray_menu(state);
    synchronize_notification_center(state);
    let panels = active_panel_viewports(state);
    PANEL_OFFSETS.with(|offsets| {
        let mut offsets = offsets.borrow_mut();
        for (panel, viewport) in &panels {
            if let Some((_, offset)) = offsets.iter_mut().find(|(old, _)| old == panel) {
                *offset = offset.clamp(0.0, f64::from((viewport.content - viewport.extent).max(0)));
            } else if offsets.len() == 1 {
                offsets.push((*panel, f64::from(viewport.offset)));
            }
        }
        offsets.retain(|(panel, _)| panels.iter().any(|(active, _)| active == panel));
    });
    let clamped_window_scroll = window_menu_state(state)
        .and_then(|menu| menu.scroll)
        .and_then(|offset| {
            panels
                .first()
                .filter(|(_, viewport)| viewport.offset != offset)
                .map(|(_, viewport)| viewport.offset)
        });
    if let Some(offset) = clamped_window_scroll {
        update_generation_state(state, |generation| {
            if let Some(menu) = &mut generation.window_menu {
                menu.scroll = Some(offset);
            }
        });
    }
    let _measured = measured(SAMPLE_SCENE_REFRESH);
    retire_unavailable_desktop_menu(state);
    synchronize_desktop_grid(state);
    apply_ready_switcher_snapshot(state);
    synchronize_portal_indicators(state);
    let (resize_zone, wake_before_idle, wake_from_idle) = settle_desktop_tracking_idle(state);
    appearance_wake(state);
    application_shortcuts_wake(state);
    prepare_shell_composition(state);
    let mig_rev_before_compose = state.migration_protocol_revision();
    compose_desktop(state, resize_zone);
    end_composed_question_settle();
    state.restore_migration_protocol_revision(mig_rev_before_compose);
    let had_non_idle_wake = wake_before_idle.is_some() || state.wake_after_micros.is_some();
    if let Some(wait) = wake_before_idle {
        request_wake(state, wait);
    }
    if let Some(wait) = wake_from_idle {
        request_wake(state, wait);
    }
    if scene_precondition_blocker(state).is_none() {
        if let Some(status_readings) = status_readings_settled() {
            let snapshot = LastSceneRefresh {
                key: SceneRefreshKey::capture(state, status_readings),
                scene_id: state.scene_id,
                capture_scene_id: state.capture_scene_id,
                background_id: state.background_id,
                cursor: state.appearance.cursor.clone(),
                cursor_effects: super::private_state::CursorEffects::of(&state.appearance),
                cursor_presentation: state.appearance.cursor_presentation,
                foreground: state.appearance.foreground.clone(),
                decorative_overlay: state.appearance.decorative_overlay.clone(),
                had_non_idle_wake,
            };
            LAST_SCENE_REFRESH.with(|last| *last.borrow_mut() = Some(snapshot));
            return;
        }
    }
    invalidate_scene_refresh_cache();
}

/// Settles state without composing: split from composition because migrations run before events and
/// composing there
/// avoids ~25k wasted Start-menu runs and double hashing inside the blocking broker round trip.
pub(super) fn settle_desktop(state: &mut DesktopState) -> Option<ResizeEdges> {
    let (resize_zone, wake_before_idle, wake_from_idle) = settle_desktop_tracking_idle(state);
    end_composed_question_settle();
    if let Some(wait) = wake_before_idle {
        request_wake(state, wait);
    }
    if let Some(wait) = wake_from_idle {
        request_wake(state, wait);
    }
    resize_zone
}

fn settle_desktop_tracking_idle(
    state: &mut DesktopState,
) -> (Option<ResizeEdges>, Option<u64>, Option<u64>) {
    // No-op in live requests (which already sample status readings), but required so test and
    // diagnostic
    // compositions outside a request draw a populated status bar.
    settle_first_status_reading(state);
    // Every response reasserts the active desktop after the interaction it
    // answered. This records its latest focus and bar order while keeping all
    // inactive windows withheld from rendering and input.
    settle_virtual_desktops(state);
    // Clears the single shared wake-up slot so only still-active animations re-arm it,
    // stopping settled animations from costing extra round trips.
    state.set_wake_after_micros(None);
    settle_window_recovery(state);
    schedule_trash_helper_wake(state);
    // The gesture's own wake-up is asked for here, after that, and it ends
    // a gesture whose window or pointer has just been taken from it before
    // anything is drawn from it.
    settle_autoscroll(state);
    settle_touchpad_gestures(state);
    // Clamp bar settle wake-up to MIN_DESKTOP_WAKE_MICROS: the broker rejects shorter intervals
    // outright
    // rather than rounding up, which would leave the desktop undrawn.
    schedule_launch_wake(state);
    schedule_transfer_mediation_wake(state);
    if let Some(wait) = bar_settle_wait() {
        request_wake(
            state,
            (wait.as_micros().min(u128::from(u64::MAX)) as u64).max(MIN_DESKTOP_WAKE_MICROS),
        );
    }
    schedule_microphone_hold_wake(state);
    // The seat's own Caps Lock, read rather than inferred, is checked here so
    // one turn of it says so once wherever the key that turned it was pressed.
    settle_caps_lock(state);
    settle_display_confirmation(state);
    settle_prompt_pointer_gestures(state);
    settle_window_attention(state);
    settle_foreground(state);
    settle_session_scenes(state);
    settle_title_sweep(state);
    // Deriving the frame here makes every path that closes a holder release
    // broker-owned pixels.
    let held_desktop_frame = held_still(&generation_state(state));
    if state.appearance.held_desktop_frame != held_desktop_frame {
        state.appearance.held_desktop_frame = held_desktop_frame;
    }
    // Borrow locked/confined pointers for the exact lifetime of the color picker so the user
    // can move it, then restore it to the client at its exact prior position on close.
    let pointer_borrowed = generation_state(state)
        .portal_color
        .as_ref()
        .is_some_and(PortalColorRequest::visible)
        || generation_state(state).snip.is_some()
        || !generation_state(state).media_warnings.is_empty();
    if state.pointer_borrowed != pointer_borrowed {
        state.pointer_borrowed = pointer_borrowed;
    }
    // Fold idle-lock deadline into the shared wake field. During generation restore (no action
    // slot),
    // never discard a portal teardown; schedule an immediate wake so the next actionable request
    // locks.
    let wake_before_idle = state.take_wake_after_micros();
    let _ = settle_idle_lock(state, false);
    schedule_power_wake(state);
    let wake_from_idle = state.take_wake_after_micros();
    schedule_automatic_display_wake(state);
    schedule_autostart(state);
    schedule_startup(state);
    // Settle fixed-picture fullscreen and kept title-bar state after input handling and before
    // tiling/composition so state and rendered geometry always agree.
    settle_fixed_picture_fullscreen(state);
    settle_tiling(state);
    settle_window_frames(state);
    if state
        .windows
        .iter()
        .any(|window| window.presentation.content_fit != window_content_fit(window))
    {
        settle_window_content_fits(state);
    }
    // Where a program's own icon stands is decided before the shell composes
    // anything, because the strip those icons stand in is what the rest of the
    // bar's status area is laid out beside.
    place_inlays(state);
    place_layer_surfaces(state);
    // Moving tray icons and newly opened tray menus update asynchronously from outside
    // the event loop, so they request TRAY_FRAME_MICROS wake-ups to redraw.
    if tray_changed() || tray_moving() || tray_menu_state().is_some() {
        request_wake(state, TRAY_FRAME_MICROS);
    }
    if notifications::events_pending() {
        request_wake(state, NOTIFICATION_FRAME_MICROS);
    }
    if let Some(pending) = generation_state(state).ui_inventory.as_ref() {
        request_wake(state, pending.remaining_micros.max(MIN_DESKTOP_WAKE_MICROS));
    }
    // A key being held down at one of this shell's own fields is the same kind
    // of thing: what it does next is a wake-up away, and it is asked for on
    // every composition so that letting the key go stops asking.
    settle_key_repeat(state);
    // Enter held on a button that grants a program a permission fills its
    // bar over a second, and is pressed when it is full.
    settle_grant_hold(state);
    settle_slow_keys(state);
    settle_mouse_keys(state);
    settle_float(state);
    settle_volume_notice(state);
    settle_feedback_notice(state);
    // A transaction advances through one broker action per round trip and its
    // grace reading advances from measured wake time. Keep buying those
    // round trips until it is cancelled, completed, or explicitly overridden.
    if generation_state(state).cancel_restored_shutdown.is_some()
        || matches!(
            generation_state(state).shutdown,
            Some(ShutdownState::Running(_))
        )
    {
        request_wake(state, SHUTDOWN_WAKE_MICROS);
    }
    // A chip's "Close all" is the same kind of thing on a smaller scale: one
    // ask travels per round trip, so a queue with anything left in it buys the
    // round trip that carries the next one.
    if !generation_state(state).closing.is_empty() {
        request_wake(state, CHIP_CLOSE_WAKE_MICROS);
    }
    // Must run after tray placement so chip strip geometry matches rendering; closes stale bar
    // chips
    // in the same response when a window closes, a bar hides, or a drag ends.
    settle_bar_open(state);
    // Must run after settle_bar_open so peek reads the visible list. The only window mutation
    // during settle;
    // preserves withheld-window invariants so no hidden window keeps keyboard focus.
    settle_window_peek(state);
    // Must run after settle_window_peek so window.shown is final for camera-inset pointer
    // ownership.
    // Snapshots question settle once so shade, pointer hold, enabled answers, and release wake
    // never desync.
    begin_composed_question_settle(state);
    settle_window_pointer_input(state);
    // The On-screen Keyboard is laid out from everything settled above, and
    // its hit test is handed exactly what is about to be drawn.
    settle_onscreen_keyboard_presentation(state);
    let resize_zone = active_resize_zone(state);
    // The cursor is drawn only on the display holding the hotspot, so it is
    // rasterized on that display's device grid; crossing onto a display with
    // another render scale refreshes the scene and redraws the cursor there.
    let pointer_grid = OutputGrid::under(state, state.pointer);
    // Shell pointer affordances (widget picker, snipping tool, resize bands) override any
    // client-requested cursor because presses there belong to the desktop.
    let generation = generation_state(state);
    let snip = generation.snip.as_ref();
    let route = InteractionRoute::of(state);
    // The shape a pointer standing on the shell or on a program wears, which
    // is the one pointer that may swing; the desktop's own tools hold still.
    let mut worn = None;
    let (cursor, presentation) = if route.shows_picker() {
        (widget_crosshair_cursor(), CursorPresentation::Generation)
    } else if route.pointer() == InteractionOwner::Authentication {
        (
            cursor_spans(pointer_grid, 0, PointerCursor::Default),
            CursorPresentation::Generation,
        )
    } else if print_claims_pointer(state) {
        let cursor = print_pointer_cursor(state);
        worn = Some(cursor);
        (
            cursor_spans(pointer_grid, cursor_growth(state), cursor),
            CursorPresentation::Generation,
        )
    } else if let Some(snip) = snip {
        let _trusted = TrustedSurface::enter();
        // During a region snip drag, use one green device pixel on the selection outline as the
        // cursor instead of an arrow/I-beam, avoiding an occlusion hole over the moving corner.
        let cursor = match (snip.mode, snip.drag, snip_target(state, snip)) {
            (SnipMode::Region, Some(drag), Some(selection)) => {
                snip_corner_cursor(pointer_grid, selection, drag.origin, state.pointer)
            }
            (SnipMode::Region, _, _) => cursor_spans(pointer_grid, 0, PointerCursor::Crosshair),
            _ => cursor_spans(pointer_grid, 0, PointerCursor::Default),
        };
        (cursor, CursorPresentation::Generation)
    } else if let Some(autoscroll) = visible_autoscroll(state) {
        // Once autoscroll has travelled, show the scroll direction cursor over the client;
        // an untravelled press may still be a client click and keeps the client's cursor.
        (
            autoscroll_cursor(pointer_grid, autoscroll, state.pointer),
            CursorPresentation::Generation,
        )
    } else if switcher_panel(state).is_some_and(|panel| panel.contains(state.pointer)) {
        // On the modal plane the client beneath still holds the pointer, so override the cursor
        // to Default while hovering over the switcher panel.
        worn = Some(PointerCursor::Default);
        (
            cursor_spans(pointer_grid, cursor_growth(state), PointerCursor::Default),
            CursorPresentation::Generation,
        )
    } else if resize_zone.is_some() {
        (
            resize_dot_cursor(pointer_grid),
            CursorPresentation::Generation,
        )
    } else if let Some(cursor) = shown_text::cursor(state) {
        worn = Some(cursor);
        (
            cursor_spans(pointer_grid, cursor_growth(state), cursor),
            CursorPresentation::Generation,
        )
    } else {
        worn = Some(state.pointer_cursor);
        (
            cursor_spans(pointer_grid, cursor_growth(state), state.pointer_cursor),
            if state.pointer_cursor == PointerCursor::ClientSurface {
                CursorPresentation::ClientSurface
            } else {
                CursorPresentation::Generation
            },
        )
    };
    // What the broker clears every output to under everything else is the
    // theme's desktop background, laid over black: the broker accepts only an
    // opaque one, and Original's is the colour it starts with.
    let [red, green, blue, _] = desktop_background_rgba();
    let x_settings = desktop_x_settings(state);
    let x_resources = appearance_x_resources();
    let (cursor, presentation) = if state.power.display_power
        != seeddesk_core::desktop_protocol::DisplayPower::On
        || generation_state(state).power.blank_requested
            != seeddesk_core::desktop_protocol::DisplayPower::On
    {
        worn = None;
        (hidden_cursor(pointer_grid), CursorPresentation::Generation)
    } else {
        (cursor, presentation)
    };
    let cursor_sleep = sleeping_cursor(state, worn, &cursor);
    let cursor_dizzy = dizzy_cursor(state, worn);
    let cursor_comet = comet_cursor(state, worn);
    // The companion sits on the pointer's own shoulder, never on the tail a
    // swinging pointer may grow.
    let cursor_companion = cursor_companion(state, &cursor, worn);
    let (cursor, cursor_swing) = match worn {
        Some(worn) => swinging_cursor(
            cursor,
            worn,
            pointer_grid.scale_percent,
            cursor_growth(state),
        ),
        None => (cursor, None),
    };
    let scene_plane = route.scanout_plane();
    let lock_screen = generation_state(state).locked();
    let credential_prompt = generation_state(state).authentication.is_some();
    let zoom = zoom_percent(state);
    settle_zoom_target(state);
    let next_input_access = input_access(state);
    let window_overlays = portal_window_overlay(state).into_iter().collect();
    let capture_scene_plane = route.capture_plane();
    state.mutate_composition_outputs(|protocol| {
        protocol.appearance.background_rgba = [red, green, blue, 255];
        protocol.appearance.x_settings = x_settings;
        protocol.appearance.x_resources = x_resources;
        protocol.appearance.cursor = cursor;
        protocol.appearance.cursor_swing = cursor_swing;
        protocol.appearance.cursor_sleep = cursor_sleep;
        protocol.appearance.cursor_dizzy = cursor_dizzy;
        protocol.appearance.cursor_comet = cursor_comet;
        protocol.appearance.cursor_companion = cursor_companion;
        protocol.appearance.cursor_presentation = presentation;
        protocol.appearance.scene_plane = scene_plane;
        protocol.appearance.lock_screen = lock_screen;
        protocol.appearance.credential_prompt = credential_prompt;
        protocol.appearance.zoom_percent = zoom;
        protocol.input_access = next_input_access;
        protocol.appearance.window_overlays = window_overlays;
        protocol.capture_scene_plane = capture_scene_plane;
    });
    // Re-request cursor_growth_wake on every composition rather than only when size changes:
    // the broker overwrites the wake-up on each state update (e.g. a key press during a shake).
    if let Some(wait) = cursor_growth_wake(state) {
        request_wake(state, wait);
    }
    if generation_state(state)
        .lock
        .is_some_and(|lock| lock.cooldown_micros > 0)
    {
        request_wake(state, LOCK_COUNTDOWN_MICROS);
    }
    // Keyboard recovery also becomes usable by itself, even on a login
    // whose display manager offers no Switch user button.
    if let Some(settle) = generation_state(state)
        .lock
        .map(|lock| lock.keyboard_settle_micros)
        .filter(|settle| *settle > 0)
    {
        request_wake(state, settle.max(MIN_DESKTOP_WAKE_MICROS));
    }
    // So is a Switch user button settling: it becomes usable by itself. A
    // screen that shows no button has nothing to wake for.
    if let Some(settle) = generation_state(state)
        .lock
        .map(|lock| lock.switch_user_settle_micros)
        .filter(|settle| *settle > 0 && state.power.switch_user_available)
    {
        request_wake(state, settle.max(MIN_DESKTOP_WAKE_MICROS));
    }
    // Which panel holds the keyboard is decided once the scene plane is,
    // because no panel holds it under a protected prompt.
    settle_layer_focus(state);
    settle_menu_catalog(state);
    let _ = notification_popup_layouts(state);
    let _ = notification_center_layout(state);
    schedule_window_recovery_view_wake(state);
    (resize_zone, wake_before_idle, wake_from_idle)
}

pub(super) const OUTPUT_DRAW: WidgetSite = widget_site!(Draw);

fn presented_runs_fit(
    scene: &SceneComposition,
    capture_scene: &SceneComposition,
    state: &DesktopState,
) -> bool {
    if scene.placements.presentations.is_empty()
        && capture_scene.placements.presentations.is_empty()
    {
        return true;
    }
    seeddesk_core::desktop_protocol::GpuScene {
        scene_backdrops: scene.backdrops_as_protocol(),
        capture_backdrops: capture_scene.backdrops_as_protocol(),
        scene_presentations: scene.presentations_as_protocol(),
        capture_presentations: capture_scene.presentations_as_protocol(),
        effect: screen_effect::chosen(screen_effect::on_battery(state)),
        ..seeddesk_core::desktop_protocol::GpuScene::default()
    }
    .validate_texture_budget(&state.outputs, &state.displays)
    .is_ok()
}

/// Draws a content-free notice on `capture_scene` while an exclusive question
/// stands on screen and an application share is running, without revealing the
/// question's kind, asking program, or content.
fn push_shared_question_notice(elements: &mut Vec<SolidSceneElement>, state: &DesktopState) {
    push_unique_output_veils(elements, state, portal_veil_rgba(), true);
    let title = ui_static("A question is waiting on this computer's screen.");
    let body =
        ui_static("Clicks and keys go to the question, not to what you see here. Esc refuses it.");
    let theme = shell_theme();
    let title_font = heading_font();
    let detail_font = body_font();
    for (index, output) in state.outputs.iter().copied().enumerate() {
        if state.outputs[..index].contains(&output) {
            continue;
        }
        let (inset, width, padding, content_width) =
            consent_panel_frame(output, 520, PORTAL_PANEL_INSET, PORTAL_PANEL_PADDING, 2);
        let title_lines = wrapped_words(title_font, title, content_width, 4);
        let body_lines = wrapped_words(detail_font, body, content_width, 6);
        let title_step = title_font.line_height + 2;
        let body_step = detail_font.line_height + 2;
        let section_gap = 10;
        let content_height = i32::try_from(title_lines.len()).unwrap_or(0) * title_step
            + if !title_lines.is_empty() && !body_lines.is_empty() {
                section_gap
            } else {
                0
            }
            + i32::try_from(body_lines.len()).unwrap_or(0) * body_step;
        let max_height = (output.height - inset * 2).max(1);
        let height = (padding * 2 + content_height).min(max_height).max(1);
        let panel = Rect {
            x: output.x + (output.width - width) / 2,
            y: output.y + (output.height - height) / 2,
            width,
            height,
        };
        let grid = OutputGrid::of(state, index);
        skin::dialog(
            &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
            &theme,
            area(panel),
            &panel_look(),
        );
        let start = elements.len();
        let text_x = panel.x + padding;
        let mut y = panel.y + padding;
        for line in &title_lines {
            push_text(elements, grid, title_font, line, text_x, y, text_rgba());
            y += title_step;
        }
        if !title_lines.is_empty() && !body_lines.is_empty() {
            y += section_gap;
        }
        for line in &body_lines {
            push_text(
                elements,
                grid,
                detail_font,
                line,
                text_x,
                y,
                start_detail_rgba(),
            );
            y += body_step;
        }
        clip_elements_from(elements, start, &[panel]);
    }
}

/// Only compose_desktop's chosen standing candidate reaches this seam.
/// Kept separate so tests can exercise adoption without a GUI renderer.
pub(super) fn adopt_scene_dwell_controller(state: &DesktopState, standing: &SceneComposition) {
    publish_dwell_controller(state, standing.dwell_controller);
}

/// Paint recovery above ordinary overlays without publishing a candidate's
/// targets. Capture gets the same controls and ordinary camera UI.
pub(super) fn overlay_scene_dwell_controller(
    composition: &mut SceneComposition,
    state: &DesktopState,
    detail: SceneDetail,
) {
    let mut rasters = std::mem::take(&mut composition.rasters);
    let mut controller = None;
    composition.overlay(|elements| {
        controller = push_dwell_controller(
            &mut SceneLayers::new(elements, &mut rasters, detail.draws_labels_as_images()),
            state,
            detail,
        );
    });
    composition.rasters = rasters;
    composition.dwell_controller = controller;
}

/// Whether the active theme comes from an Asset Repository rather than
/// SeedDesk's own Original or built-in themes.
pub(super) fn active_theme_is_repository() -> bool {
    seeddesk_ui::appearance::theme::with(|theme| theme.name.starts_with("repository:"))
}

/// Whether an exclusive plane (lock screen, exclusive consent) or
/// administrator/credential prompt is active — the surfaces that pause every
/// theme and every pointer effect regardless of theme origin.
pub(super) fn exclusive_or_auth(state: &DesktopState) -> bool {
    let generation = generation_state(state);
    state.appearance.scene_plane == ScenePlane::Exclusive
        || generation.locked()
        || generation.authentication.is_some()
}

/// The two compositions the answer carries, drawn from a desktop
/// [`settle_desktop`] has already brought up to date.
pub(super) fn compose_desktop(state: &mut DesktopState, resize_zone: Option<ResizeEdges>) {
    synchronize_portal_cards(state);
    apply_deferred_status_presence(state);
    if !generation_state(state).portal_print_completions.is_empty() {
        request_wake(state, 1_000_000);
    }
    // Clamp wait_micros to MIN_DESKTOP_WAKE_MICROS: a shorter remainder wake-up is rejected
    // outright
    // by the broker and fails the generation, whereas clamping still finishes it in one round trip.
    if let Some(p) = generation_state(state).portal_print.as_ref() {
        if p.wait_micros > 0 {
            request_wake(state, p.wait_micros.max(MIN_DESKTOP_WAKE_MICROS));
        }
    }
    // A file question whose window has not claimed it yet is waited for, so a
    // window that never arrives ends as a refusal rather than as a program
    // waiting on nothing.
    if let Some(chooser) = generation_state(state).portal_file_chooser.as_ref() {
        if chooser.window.is_none() && chooser.claim_wait_micros > 0 {
            request_wake(
                state,
                chooser.claim_wait_micros.max(MIN_DESKTOP_WAKE_MICROS),
            );
        }
    }
    if let Some(color) = generation_state(state).portal_color.as_ref() {
        request_wake(state, color.remaining_micros.max(MIN_DESKTOP_WAKE_MICROS));
    }
    let choosing_control_target = generation_state(state)
        .widget_picker
        .as_ref()
        .is_some_and(|picker| picker.purpose == DesktopPickerPurpose::WindowControl);
    let question_in_shares = InteractionRoute::of(state).question_shown_in_shares();
    let trusted_overlay = {
        let generation = generation_state(state);
        choosing_control_target
            || generation.locked()
            || generation.shutdown.is_some()
            || generation.authentication.is_some()
            || display_confirmation_visible(state)
            || scene_keyboard::drawn_keyboard_panel(state).is_some()
            || (!generation.media_warnings.is_empty() && media_warning_layout(state).is_some())
    };
    {
        let _trusted = trusted_overlay.then(TrustedSurface::enter);
        settle_retained_focus(state);
    }
    // While a text selection's press is held, a composition that would
    // change what is selected is not shown: what the broker shows now is
    // kept to be put back.
    let published = shown_text::holding().then(|| {
        let mut held = PublishedComposition::of(state);
        window_bend::flatten_held_concertina(&mut held.gpu_scene);
        held
    });
    shown_text::begin_composing();
    // Where every transition stands is decided once for the whole answer,
    // however many times the ladder below composes it.
    begin_motion_frame(state);
    // The sparks typing throws, on this answer's moment and before the
    // counter beside them is drawn; they fly once the particles are declared.
    settle_typing_sparks(state);

    // Exclusive planes (lock screen, exclusive consent) and credential prompts
    // pause every theme and every pointer effect. Open host cards, private
    // fields, the On-screen Keyboard, ordinary dialogs and notices pause
    // theme effects only when an Asset Repository theme is active; built-in
    // themes, Original and SeedDesk's own pointer effects keep running.
    let exclusive_or_auth = exclusive_or_auth(state);
    let repository_theme = active_theme_is_repository();
    let factual_shell_plane =
        state.appearance.scene_plane == ScenePlane::Exclusive || trusted_overlay;
    let factual_client_private =
        state.target_geometry.caret_sensitive || state.target_geometry.host_card_shown;
    let factual_private_plane = factual_shell_plane || factual_client_private;
    let effect_shell_plane = exclusive_or_auth || (repository_theme && trusted_overlay);
    let effect_client_private = repository_theme && factual_client_private;
    let effect_private_plane = effect_shell_plane || effect_client_private;
    let playing = session_scene_active(state);
    let behind_prompt = playing
        && (generation_state(state).locked()
            || matches!(
                generation_state(state).shutdown,
                Some(ShutdownState::Running(_))
            ));
    let settling = seeddesk_ui::appearance::settling();
    let compose_at = |rungs: SceneRungs| {
        let detail = rungs.standing;
        let (mut scene, mut capture_scene) =
            compose_scene_pair_at(state, resize_zone, rungs, behind_prompt);
        let mut trusted = scene.overlay_portals(state, detail, trusted_overlay);
        // Some private controls are known only when painted. For exclusive
        // surfaces and repository themes, drop the sheet before publication
        // and remake just the affected layers flat, including chrome already
        // lowered to solids.
        let redraw = if effect_shell_plane
            || (repository_theme
                && (trusted.is_some()
                    || scene.shows_dialog()
                    || shown_text::client_private_unplaced(state)))
        {
            window_bend::discard_fabric() | window_bend::discard_concertina()
        } else if effect_client_private {
            // A desktop switch folds every display at once; a draped window
            // bends only where it stands.
            window_bend::discard_fabric_where(|window| {
                state.windows.iter().any(|shown| {
                    shown.id == window
                        && shown_text::client_private_reaches_display_of(state, shown.rectangle)
                })
            }) | window_bend::discard_concertina()
        } else {
            window_bend::concertina_missing_chrome(&scene, &capture_scene)
                && window_bend::discard_concertina()
        };
        if redraw {
            drop(trusted);
            (scene, capture_scene) =
                compose_scene_pair_at(state, resize_zone, rungs, behind_prompt);
            trusted = scene.overlay_portals(state, detail, trusted_overlay);
        }
        let effect_private_plane = effect_private_plane || (repository_theme && trusted.is_some());
        let effect_dialog = repository_theme && scene.shows_dialog();
        // Lock and shutdown scenes are already behind their controls.
        if playing && !behind_prompt && !effect_private_plane && !effect_dialog {
            scene.decorate(|elements| push_session_scene(elements, state));
        }
        overlay_scene_dwell_controller(&mut scene, state, detail);
        if has_active_reactions() && !effect_private_plane && !effect_dialog {
            scene.decorate(|elements| push_desktop_reactions(elements, state));
        }
        scene.overlay(|elements| {
            push_media_warning(elements, state);
            if let Some(prompt) = generation_state(state)
                .authentication
                .as_ref()
                .filter(|_| !display_confirmation_visible(state))
            {
                push_polkit_prompt(elements, state, prompt, detail);
            }
            push_display_confirmation(elements, state);
            push_shell_focus(elements, state);
            push_interaction_picker(elements, state, detail);
        });
        {
            let generation = generation_state(state);
            if displays_on(state, &generation)
                && (generation.authentication.is_some() || display_confirmation_visible(state))
            {
                scene.overlay_layers(detail.draws_labels_as_images(), |layers| {
                    push_portal_indicators(layers, state);
                    push_camera_awareness(layers, state);
                });
            }
        }
        drop(trusted);
        let draw_typing_combo = !exclusive_or_auth
            && !state.target_geometry.focused_caret_sensitive
            && typing_sparks_active();
        if draw_typing_combo {
            let mut avoid: Vec<Rect> = shown_text::drawn_dialogs(&scene.drawn).collect();
            avoid.extend(
                shell_outputs(state)
                    .into_iter()
                    .filter(|output| output.shows_bar())
                    .map(bar_rect),
            );
            if let Some(panel) = scene_keyboard::drawn_keyboard_panel(state) {
                avoid.push(panel);
            }
            scene.built_in_overlay(|elements| push_typing_combo(elements, state, &avoid));
        }
        {
            if choosing_control_target || question_in_shares {
                capture_scene
                    .trusted_from
                    .get_or_insert(capture_scene.elements.len());
            }
            let _trusted = capture_scene.trusted_from.map(|_| TrustedSurface::enter());
            overlay_scene_dwell_controller(&mut capture_scene, state, detail);
            if question_in_shares {
                capture_scene.overlay(|elements| push_shared_question_notice(elements, state));
            }
            capture_scene.overlay(|elements| push_interaction_picker(elements, state, detail));
        }
        let background = compose_background(state, detail);
        if settling {
            for composition in [&mut scene, &mut capture_scene] {
                let _trusted = composition.trusted_from.map(|_| TrustedSurface::enter());
                let veil_from = composition.elements.len();
                composition.overlay(|elements| {
                    push_output_veils(elements, state, appearance_settling_veil_rgba(), true);
                });
                composition.output_veils = Some(veil_from..composition.elements.len());
            }
        }
        (scene, capture_scene, background)
    };
    // A surface on its way is presented apart while the broker's textures
    // hold every run presented so; when they would not, the answer is
    // composed again with every surface on its way drawn as moved solids.
    let mut unpresented = None;
    let (mut scene, mut capture_scene, background, rungs, refused) = loop {
        let mut rungs = SceneRungs::TOP;
        let mut refused = None;
        let (mut scene, mut capture_scene, mut background) = compose_at(rungs);
        // Walk the ladder against the busiest single display's budget (matching broker rejection)
        // rather than total desktop elements, so extra monitors' bars do not force premature detail
        // loss.
        loop {
            let cost = SceneCost::of(&scene, &capture_scene, &background.elements, &state.outputs);
            if cost.fits() {
                break;
            }
            let Some(lower) = rungs.below(cost, Moving::last_drawn()) else {
                break;
            };
            refused = Some((rungs.standing, cost));
            rungs = lower;
            (scene, capture_scene, background) = compose_at(rungs);
        }
        if unpresented.is_none() && !presented_runs_fit(&scene, &capture_scene, state) {
            window_bend::discard_concertina();
            unpresented = Some(UnpresentedScope::enter());
            continue;
        }
        #[cfg(test)]
        COMPOSED_RUNGS.with(|composed| composed.set(Some(rungs)));
        break (scene, capture_scene, background, rungs, refused);
    };
    // High contrast takes the shell's areas dark and its edges and marks —
    // the runs no more than two pixels across — light; text is drawn as
    // rasters and goes light where it is drawn, and pictures keep their
    // colours. Apply it before writing the foreground copy so the copy takes
    // the finished colours, and before `bar::settle_mechanism` or a withheld
    // composition can remove rasters or return early.
    if seeddesk_ui::appearance::high_contrast() {
        scene.apply_contrast();
        capture_scene.apply_contrast();
    }
    let foreground = compose_foreground(state, &scene);
    state.mutate_composition_outputs(|protocol| {
        protocol.appearance.foreground = foreground;
    });
    // The ladder has selected the standing scene: the text it shows, over
    // the desktop's own, is the text a person can select.
    let shown = shown_text::assemble(
        state,
        (background.drawn.as_slice(), background.elements.as_slice()),
        (scene.drawn.as_slice(), scene.elements.as_slice()),
    );
    let factual_private_input =
        factual_private_plane || scene.trusted_from.is_some() || scene.shows_dialog();
    let factual_shell_private = factual_shell_plane
        || scene.private_overlay
        || scene.shows_private_dialog()
        || shown_text::client_private_unplaced(state);
    let factual_notices = scene.trusted_from.is_some();
    let effect_private_input =
        effect_private_plane || (repository_theme && (factual_notices || scene.shows_dialog()));
    let effect_shell_private = effect_shell_plane
        || (repository_theme
            && (scene.private_overlay
                || scene.shows_private_dialog()
                || shown_text::client_private_unplaced(state)));
    let effect_notices = repository_theme && factual_notices;
    bar::settle_mechanism(state, effect_private_input, &mut scene, &mut capture_scene);
    // Bar marks can stay up for the entire session. For repository themes they
    // still suppress overlays; for built-in themes, non-exclusive surfaces
    // leave effects running.
    let status_only = scene.status_only && !factual_shell_private && !factual_private_plane;
    let background_private =
        effect_private_input && !(status_only && theme_access::built_in_window_ground(state));
    let access = theme_access::for_composition(state, background_private);
    // Retire held artwork even when a selected line has changed. Publish
    // the actual authority of the replacement so its own revocation can
    // still displace that selection before release.
    let retiring = contours::retiring()
        || braid::retiring()
        || growth::retiring()
        || flock::retiring()
        || inlay::retiring()
        || photogram::retiring()
        || magnetism::retiring();
    let candidate_access = if retiring { &None } else { &access };
    if !shown_text::composed(shown, factual_private_input, candidate_access) {
        drop(unpresented);
        end_motion_frame(state);
        window_bend::discard_concertina();
        strings::forget_contact();
        backgrounds::discard_on_hold();
        if let Some(published) = published {
            published.restore(state);
        }
        return;
    }
    // A held selection may reject the scene. Reconstruct title artwork
    // only for the composition that will actually be shown.
    kinegram::finish(
        state,
        effect_private_input,
        &mut scene,
        &mut capture_scene,
        &background.elements,
    );
    journal_rung(rungs, refused, || {
        SceneCost::of(&scene, &capture_scene, &background.elements, &state.outputs)
    });
    adopt_scene_dwell_controller(state, &scene);
    // The skins' shaped boxes travel beside the solids they stand under; the
    // capture keeps its own copy, without the curtains drawn only on screen.
    let count = scene.elements.len();
    state.appearance.gpu_scene.scene_decorations = scene
        .decorations
        .iter()
        .rev()
        .map(|&[start, end]| [(count - end) as u32, (count - start) as u32])
        .collect();
    state.appearance.gpu_scene.scene_boxes = scene.boxes_as_protocol();
    state.appearance.gpu_scene.capture_boxes = capture_scene.boxes_as_protocol();
    state.appearance.gpu_scene.scene_backdrops = scene.backdrops_as_protocol();
    state.appearance.gpu_scene.capture_backdrops = capture_scene.backdrops_as_protocol();
    state.appearance.gpu_scene.scene_presentations = scene.presentations_as_protocol();
    state.appearance.gpu_scene.capture_presentations = capture_scene.presentations_as_protocol();
    drop(unpresented);
    let public: &mut ProtocolDesktopState = state;
    fitted_backdrops(
        &mut public.appearance.gpu_scene,
        &public.outputs,
        &public.displays,
    );
    state.appearance.gpu_scene.scene = std::mem::take(&mut scene.primitives);
    state.appearance.gpu_scene.capture = std::mem::take(&mut capture_scene.primitives);
    living_background::advance_waves(state, background_private);
    route::advance(state, background_private);
    puppet::advance(state, effect_private_input);
    growth::advance(state, background_private);
    let plucks = strings::advance(state, background_private);
    granular::advance(state, background_private);
    photogram::advance(state, background_private);
    flock::advance(state, background_private);
    inlay::advance(state, background_private);
    let draw_flair = !exclusive_or_auth
        && !effect_private_plane
        && !(repository_theme && scene.shows_dialog())
        && pointer_flair_active();
    let decorative_overlay = if draw_flair {
        compose_decorative_overlay(state)
    } else {
        DecorativeOverlay::default()
    };
    state.mutate_composition_outputs(|protocol| {
        protocol.appearance.decorative_overlay = decorative_overlay;
    });
    end_motion_frame(state);
    // The particles the theme sends flying at the desktop's events, after
    // the windows' presentations they may ride on; Original sends none.
    // Built-in themes, pointer effects, and typing sparks keep running over
    // cards, unfocused private fields, dialogs and notices, pausing only on
    // exclusive planes, credential prompts, and (for typing sparks) focused
    // sensitive fields.
    particles::declare(
        state,
        effect_shell_private || effect_notices,
        exclusive_or_auth || state.target_geometry.focused_caret_sensitive,
    );
    if exclusive_or_auth {
        forget_pointer_flair();
        state.mutate_composition_outputs(|protocol| {
            protocol.appearance.decorative_overlay = DecorativeOverlay::default();
        });
        forget_typing_sparks();
        let appearance = &mut state.appearance;
        appearance.cursor_swing = None;
        appearance.cursor_sleep = None;
        appearance.cursor_dizzy = None;
        appearance.cursor_comet = None;
        appearance.cursor_companion = None;
    } else {
        if effect_shell_private
            || (repository_theme && shown_text::private_input_shown_at(state, state.pointer))
        {
            forget_pointer_flair();
            state.mutate_composition_outputs(|protocol| {
                protocol.appearance.decorative_overlay = DecorativeOverlay::default();
            });
        }
        if typing_sparks_paused(state) {
            forget_typing_sparks();
        }
    }
    state.appearance.gpu_scene.effect = if effect_shell_private || effect_notices {
        None
    } else {
        screen_effect::chosen(screen_effect::on_battery(state))
    };
    state.appearance.gpu_scene.background_program = living_background::chosen(state);
    let scene_drawn = std::mem::take(&mut scene.drawn);
    let capture_drawn = std::mem::take(&mut capture_scene.drawn);
    #[cfg(test)]
    let scene_trusted_flags = scene.trusted_elements();
    let (elements, rasters) = scene.finalized();
    let (capture_elements, capture_rasters) = capture_scene.finalized();
    schedule_warning_controls(state);
    state.scene = elements;
    state.scene_rasters = rasters;
    // A composed scene names itself, so anything that composes one — a
    // migration, a key, an event — leaves the state saying exactly which
    // composition it is holding.
    state.scene_id = composition_identity(&state.scene, &state.scene_rasters);
    #[cfg(test)]
    record_scene_trusted(state.scene_id, scene_trusted_flags);
    shown_text::published(
        state.scene_id,
        factual_private_input,
        factual_shell_private,
        status_only,
        shown_text::client_private_areas(state),
        access,
    );
    // capture_scene exposes the ordinary shell to monitor capture while omitting consent curtains,
    // source previews, and sharing controls; the broker renders both without knowing why.
    state.capture_scene = capture_elements;
    state.capture_scene_rasters = capture_rasters;
    state.capture_scene_id =
        composition_identity(&state.capture_scene, &state.capture_scene_rasters);
    // The desktop is named the same way and travels the same way, and is
    // cleared by `settled` when it is the one the broker already holds.
    state.background = background.elements.as_ref().clone();
    state.background_rasters.clear();
    if !generation_state(state).locked() {
        let mut solids = std::mem::take(&mut state.background);
        state.background_rasters = desktop_background_art(state, &mut solids);
        state.background = solids;
    }
    flow_print::lay_out(state, effect_private_input);
    dimensions::append(state, effect_private_input);
    route::append(state);
    puppet::append(state);
    optics::append(state, background_private);
    contours::append(state, background_private);
    magnetism::append(state, background_private);
    braid::append(state, background_private);
    growth::append(state);
    strings::append(state, plucks);
    granular::append(state);
    flock::append(state);
    inlay::append(state);
    photogram::append(state);
    state.background_id = if state.background.len() == background.elements.len()
        && state.background_rasters.is_empty()
    {
        background.identity
    } else {
        composition_identity(&state.background, &state.background_rasters)
    };
    retained_scene::emit_desktop_scenes(
        state,
        &scene_drawn,
        &capture_drawn,
        background.drawn.as_slice(),
    );
    // A prefetch can complete during composition too. Schedule from the
    // targets actually drawn, after the last layout pass observed them.
    let polkit_wait = generation_state(state)
        .authentication
        .as_ref()
        .and_then(polkit_settle_wait);
    for wait in [
        menu_catalog_settle_wait(),
        notification_settle_wait(),
        polkit_wait,
        consent_settle_wait(state),
        portal_question_settle_wait(state),
    ]
    .into_iter()
    .flatten()
    {
        request_wake(
            state,
            (wait.as_micros().min(u128::from(u64::MAX)) as u64).max(MIN_DESKTOP_WAKE_MICROS),
        );
    }
}

/// Shades each shown window of a file question while it settles, cut to the
/// displays it crosses: the dialog takes no input meanwhile, and says so.
fn push_settling_question_shades(elements: &mut Vec<SolidSceneElement>, state: &DesktopState) {
    for window in settling_question_window_rectangles(state) {
        for (index, output) in state.outputs.iter().copied().enumerate() {
            let left = window.x.max(output.x);
            let top = window.y.max(output.y);
            let right = (window.x + window.width).min(output.x + output.width);
            let bottom = (window.y + window.height).min(output.y + output.height);
            if right <= left || bottom <= top {
                continue;
            }
            push_veil(
                elements,
                OutputGrid::of(state, index),
                Rect {
                    x: left,
                    y: top,
                    width: right - left,
                    height: bottom - top,
                },
                settling_veil_rgba(),
                false,
            );
        }
    }
}

/// What a composition publishes, kept to be put back when one is withheld
/// ([`shown_text::composed`]).
pub(super) struct PublishedComposition {
    scene: Vec<SolidSceneElement>,
    scene_rasters: Vec<RasterSceneElement>,
    scene_id: u64,
    capture_scene: Vec<SolidSceneElement>,
    capture_scene_rasters: Vec<RasterSceneElement>,
    capture_scene_id: u64,
    background: Vec<SolidSceneElement>,
    background_rasters: Vec<RasterSceneElement>,
    background_id: u64,
    gpu_scene: seeddesk_core::desktop_protocol::GpuScene,
    decorative_overlay: DecorativeOverlay,
}

impl PublishedComposition {
    pub(super) fn of(state: &DesktopState) -> Self {
        Self {
            scene: state.scene.clone(),
            scene_rasters: state.scene_rasters.clone(),
            scene_id: state.scene_id,
            capture_scene: state.capture_scene.clone(),
            capture_scene_rasters: state.capture_scene_rasters.clone(),
            capture_scene_id: state.capture_scene_id,
            background: state.background.clone(),
            background_rasters: state.background_rasters.clone(),
            background_id: state.background_id,
            gpu_scene: state.appearance.gpu_scene.clone(),
            decorative_overlay: state.appearance.decorative_overlay.clone(),
        }
    }

    pub(super) fn restore(self, state: &mut DesktopState) {
        state.scene = self.scene;
        state.scene_rasters = self.scene_rasters;
        state.scene_id = self.scene_id;
        state.capture_scene = self.capture_scene;
        state.capture_scene_rasters = self.capture_scene_rasters;
        state.capture_scene_id = self.capture_scene_id;
        state.background = self.background;
        state.background_rasters = self.background_rasters;
        state.background_id = self.background_id;
        state.appearance.gpu_scene = self.gpu_scene;
        state.appearance.decorative_overlay = self.decorative_overlay;
    }
}

/// Composes pointer flair into a separate decorative overlay plane so rapid
/// pointer trails, click bursts, and reticles never shift shell box/raster
/// indices or invalidate retained shell layers.
fn compose_decorative_overlay(state: &DesktopState) -> DecorativeOverlay {
    let mut elements = Vec::new();
    let placements = {
        let sink = PlacementSink::open(&elements);
        push_pointer_flair(&mut elements, state);
        sink.close()
    };
    if elements.is_empty() && placements.boxes.is_empty() {
        return DecorativeOverlay::default();
    }
    for solid in &mut elements {
        solid.pointer_opaque = false;
    }
    let count = elements.len();
    let boxes: Vec<SceneBox> = placements
        .boxes
        .iter()
        .rev()
        .map(|placed| SceneBox {
            solid_elements_before: (count - placed.behind) as u32,
            value: placed.value.clone(),
            clip: placed.clip.clone(),
        })
        .collect();
    elements.reverse();
    if elements.len() > MAX_DECORATIVE_OVERLAY_SOLIDS || boxes.len() > MAX_DECORATIVE_OVERLAY_BOXES
    {
        elements.truncate(MAX_DECORATIVE_OVERLAY_SOLIDS);
        let limit = elements.len() as u32;
        let boxes = boxes
            .into_iter()
            .filter(|placed| placed.solid_elements_before <= limit)
            .take(MAX_DECORATIVE_OVERLAY_BOXES)
            .collect();
        return DecorativeOverlay { elements, boxes };
    }
    DecorativeOverlay { elements, boxes }
}

/// Cached desktop grid composition: kept across pointer-motion shell recompositions because the
/// desktop grid only changes on directory updates, display layout changes, or entry-name shedding.
#[derive(Clone)]
pub(super) struct DesktopComposition {
    pub(super) key: DesktopCompositionKey,
    pub(super) elements: Rc<Vec<SolidSceneElement>>,
    pub(super) identity: u64,
    pub(super) drawn: Rc<shown_text::DrawnText>,
}

/// Everything the desktop's composition is derived from. Two states agreeing
/// on all of it compose the very same desktop.
#[derive(Clone)]
pub(super) struct DesktopCompositionKey {
    /// Compared by Rc identity rather than string contents because directory updates replace the
    /// listing whole; None when locked/curtained or no display hosts the grid.
    pub(super) entries: Option<Rc<Vec<DesktopEntry>>>,
    pub(super) available: Rc<Vec<bool>>,
    pub(super) unavailable: Option<String>,
    pub(super) total: usize,
    pub(super) output: Option<ShellOutput>,
    pub(super) scale_percent: u32,
    /// Key on draws_entry_names rather than SceneDetail: keying on the rung would miss the cache
    /// on every detail-ladder pass (e.g. open Start menu) even when grid output is identical.
    pub(super) draws_entry_names: bool,
    /// A print needs solid grounds under the desktop's marks and labels.
    pub(super) print_ground: Option<[u8; 4]>,
    /// The selection the person made of the shell's text, which the grid's
    /// names are drawn with ([`shown_text::highlights_key`]).
    pub(super) highlights: u64,
}

impl PartialEq for DesktopCompositionKey {
    fn eq(&self, other: &Self) -> bool {
        let listing = match (&self.entries, &other.entries) {
            (Some(left), Some(right)) => Rc::ptr_eq(left, right),
            (None, None) => true,
            _ => false,
        };
        listing
            && Rc::ptr_eq(&self.available, &other.available)
            && self.unavailable == other.unavailable
            && self.total == other.total
            && self.output == other.output
            && self.scale_percent == other.scale_percent
            && self.draws_entry_names == other.draws_entry_names
            && self.print_ground == other.print_ground
            && self.highlights == other.highlights
    }
}

thread_local! {
    pub(super) static DESKTOP_COMPOSITION: RefCell<Option<DesktopComposition>> =
        const { RefCell::new(None) };
}

pub(super) const BACKGROUND_DRAW: WidgetSite = widget_site!(Draw);

pub(super) fn compose_background(state: &DesktopState, detail: SceneDetail) -> DesktopComposition {
    // A curtained session shows nothing of the desktop it stands over.
    let output = desktop_output(state).filter(|_| !generation_state(state).locked());
    let _ground = backgrounds::GridGround::enter(state, output.map(|(index, _)| index));
    let listing = output.map(|_| desktop_listing());
    let key = DesktopCompositionKey {
        entries: listing.as_ref().map(|(entries, _)| Rc::clone(entries)),
        available: desktop_availability(),
        unavailable: desktop_unavailable(),
        total: listing.map_or(0, |(_, total)| total),
        output: output.map(|(_, output)| output),
        scale_percent: output.map_or(MIN_DISPLAY_SCALE_PERCENT, |(index, _)| {
            OutputGrid::of(state, index).scale_percent
        }),
        draws_entry_names: detail.draws_entry_names(),
        print_ground: print_ground(),
        highlights: shown_text::highlights_key(),
    };
    if let Some(composed) =
        DESKTOP_COMPOSITION.with(|cached| cached.borrow().clone().filter(|held| held.key == key))
    {
        return composed;
    }
    let _measured = measured(SAMPLE_DESKTOP_COMPOSE);
    let mut elements = Vec::new();
    let ((), drawn) = shown_text::recording(|| {
        if let (Some((index, output)), Some(entries)) = (output, key.entries.as_ref()) {
            push_desktop_grid(
                &mut elements,
                OutputGrid::of(state, index),
                output,
                entries,
                &key.available,
                key.total,
                key.draws_entry_names,
            );
        }
    });
    elements.reverse();
    let composed = DesktopComposition {
        key,
        identity: scene_identity(&elements),
        elements: Rc::new(elements),
        drawn: Rc::new(drawn),
    };
    DESKTOP_COMPOSITION.with(|cached| *cached.borrow_mut() = Some(composed.clone()));
    composed
}

pub(super) const WINDOW_DRAW: WidgetSite = widget_site!(Draw);

/// One composition with everything at `detail`, the moving surfaces
/// included, as a test asks for one; the desktop composes through the
/// ladder ([`compose_scene_at`]).
#[cfg(test)]
pub(super) fn compose_scene(
    state: &DesktopState,
    resize_zone: Option<ResizeEdges>,
    detail: SceneDetail,
) -> SceneComposition {
    compose_scene_at(
        state,
        resize_zone,
        SceneRungs::both(detail),
        state.appearance.scene_plane,
    )
}

/// Share the capture base except when the projections cut different
/// openings or a visible-only scene plays behind the prompt. Both are
/// candidates within one motion frame and detail-ladder attempt.
fn compose_scene_pair_at(
    state: &DesktopState,
    resize_zone: Option<ResizeEdges>,
    rungs: SceneRungs,
    behind_prompt: bool,
) -> (SceneComposition, SceneComposition) {
    forget_moving_chrome();
    let capture = compose_scene_at(state, resize_zone, rungs, state.capture_scene_plane);
    let different_cuts = state.appearance.scene_plane.cuts_inlay_slots()
        != state.capture_scene_plane.cuts_inlay_slots();
    let split_base = different_cuts && {
        let outputs = shell_outputs(state);
        state
            .inlays
            .iter()
            .filter(|inlay| inlay.mapped)
            .filter_map(|inlay| inlay.placement)
            .any(|slot| {
                outputs.iter().any(|output| {
                    output.shows_bar()
                        && SceneRect::from_logical(slot).intersects(bar_rect(*output))
                })
            })
    };
    let scene = if behind_prompt || split_base {
        compose_recorded_scene(
            state,
            resize_zone,
            rungs,
            state.appearance.scene_plane,
            behind_prompt,
        )
    } else {
        capture.clone()
    };
    (scene, capture)
}

/// Composes the scene at rungs.standing / rungs.moving; bar backing follows this projection's
/// scene_plane rather than any other projection sharing DesktopState.
pub(super) fn compose_scene_at(
    state: &DesktopState,
    resize_zone: Option<ResizeEdges>,
    rungs: SceneRungs,
    scene_plane: ScenePlane,
) -> SceneComposition {
    compose_recorded_scene(state, resize_zone, rungs, scene_plane, false)
}

fn compose_recorded_scene(
    state: &DesktopState,
    resize_zone: Option<ResizeEdges>,
    rungs: SceneRungs,
    scene_plane: ScenePlane,
    behind_prompt: bool,
) -> SceneComposition {
    let (mut composition, drawn) = shown_text::recording(|| {
        compose_scene_drawing(state, resize_zone, rungs, scene_plane, behind_prompt)
    });
    composition.drawn = drawn;
    composition
}

fn displays_on(state: &DesktopState, generation: &GenerationState) -> bool {
    state.power.display_power == seeddesk_core::desktop_protocol::DisplayPower::On
        && generation.power.blank_requested == seeddesk_core::desktop_protocol::DisplayPower::On
}

pub(super) fn snip_holds_picture(state: &DesktopState, generation: &GenerationState) -> bool {
    generation.snip.as_ref().is_some_and(|snip| {
        snip.kind == SnipKind::Picture
            && state.appearance.held_desktop_frame
                == Some(HeldDesktopFrame {
                    frame: snip.frame,
                    presented: true,
                })
    })
}

fn compose_scene_drawing(
    state: &DesktopState,
    resize_zone: Option<ResizeEdges>,
    rungs: SceneRungs,
    scene_plane: ScenePlane,
    behind_prompt: bool,
) -> SceneComposition {
    let detail = rungs.standing;
    let _chrome = MovingChromeRung::enter(rungs.chrome);
    let _measured = measured(SAMPLE_SCENE_COMPOSE);
    // Ensure one status reading exists before composing: live requests already took it,
    // while cost-model passes, tests, and diagnostics need it populated here.
    settle_first_status_reading(state);
    let generation = generation_state(state);
    let session_end_directive = requested_session_end_directive(&generation);
    let pointer_grid = OutputGrid::under(state, state.pointer);
    let mut elements = Vec::new();
    let mut rasters = Vec::new();
    let held_picture = snip_holds_picture(state, &generation);
    if !displays_on(state, &generation) {
        // A display asked to be off shows black whatever the theme.
        for output in &state.outputs {
            push_solid(
                &mut elements,
                *output,
                seeddesk_ui::appearance::theme::Color::BLACK.premultiplied(),
                true,
            );
        }
        return SceneComposition {
            prints: kinegram::Slots::default(),
            dwell_controller: None,
            decorations: Vec::new(),
            trusted_runs: Vec::new(),
            trusted_from: None,
            notice_runs: Vec::new(),
            private_overlay: false,
            status_only: false,
            elements,
            rasters,
            primitives: Vec::new(),
            placements: Placements::default(),
            placing: false,
            drawn: Vec::new(),
            microphone_slots: Vec::new(),
            output_veils: None,
        };
    }
    // The broker draws no box over a frame it is holding, so a held
    // picture's tools are drawn here whatever their skins ask for; only a
    // backdrop is placed there, to blur the picture as it would the desktop.
    let sink = (!held_picture).then(PrimitiveSink::open);
    let placements = if held_picture {
        PlacementSink::over_held_picture(&elements)
    } else {
        PlacementSink::open(&elements)
    };
    // A curtain owns the whole drawing. On an ordinary desktop the
    // shutdown plate and the keyboard start a protected layer above
    // the windows and bars. Keep its lower boundary for contrast.
    let curtain =
        generation.locked() || matches!(generation.shutdown, Some(ShutdownState::Confirmation(_)));
    let mut trusted = (curtain || held_picture).then(|| (0, TrustedSurface::enter()));
    let mut trusted_runs = Vec::new();
    let mut status_runs = 0;
    let mut notice_runs = Vec::new();
    let mut microphone_slots = Vec::new();
    let mut prints = kinegram::Slots::default();
    if let (Some(_), Some(ShutdownState::Confirmation(confirmation))) =
        (generation.lock, generation.shutdown.as_ref())
    {
        // Shutdown confirmation (Super+Escape) draws on its own curtain over every screen
        // above the lock screen, hiding the lock prompt until answered.
        push_shutdown_confirmation(
            &mut elements,
            state,
            confirmation,
            session_end_directive,
            detail,
        );
    } else if let Some(lock) = generation.lock {
        let prompt_output = lock_text_output(state);
        for (index, output) in state.outputs.iter().copied().enumerate() {
            if state
                .displays
                .get(index)
                .is_some_and(|display| display.mirror_of.is_some())
            {
                continue;
            }
            push_curtain(&mut elements, OutputGrid::of(state, index), output);
            push_lock_background(state, output, &mut elements, &mut rasters);
        }
        if behind_prompt {
            push_session_scene(&mut elements, state);
        }
        if let Some(index) = prompt_output.filter(|&index| {
            !state
                .displays
                .get(index)
                .is_some_and(|display| display.mirror_of.is_some())
        }) {
            let output = state.outputs[index];
            let grid = OutputGrid::of(state, index);
            if detail.draws_controls() {
                push_lock_prompt(
                    &mut elements,
                    grid,
                    output,
                    lock,
                    generation.clock,
                    detail.draws_labels_as_images(),
                );
                push_lock_account_picture(
                    &mut SceneLayers::new(
                        &mut elements,
                        &mut rasters,
                        detail.draws_labels_as_images(),
                    ),
                    grid,
                    output,
                );
                if state.power.switch_user_available {
                    push_lock_switch_user(&mut elements, grid, output, lock);
                }
            }
            // Lock forecast card is drawn below the lock prompt and sheds detail before
            // the prompt field when a display cannot fit both.
            push_lock_forecast(
                &mut SceneLayers::new(&mut elements, &mut rasters, detail.draws_labels_as_images()),
                grid,
                state,
                lock,
                detail,
            );
            push_lock_cards(
                &mut SceneLayers::new(&mut elements, &mut rasters, detail.draws_labels_as_images()),
                grid,
                state,
                detail,
            );
            if detail.draws_controls() {
                push_lock_keyboard(&mut elements, grid, state, output, lock);
            }
        }
        // A shutdown Super+Escape began here keeps its plate on the curtain,
        // so the person can see it and stop it, wait, or end it anyway, while
        // the prompt stays theirs to unlock with.
        if let Some(ShutdownState::Running(transaction)) = generation.shutdown.as_ref() {
            push_shutdown_progress(
                &mut elements,
                state,
                transaction,
                session_end_directive,
                detail,
            );
        }
    } else if let Some(ShutdownState::Confirmation(confirmation)) = generation.shutdown.as_ref() {
        push_shutdown_confirmation(
            &mut elements,
            state,
            confirmation,
            session_end_directive,
            detail,
        );
    } else if held_picture {
        // Broker-held pixels already contain the frozen frame as Print captured it;
        // compose only the live snip UI over that opaque base so the still frame never mutates.
        push_snip(
            SceneLayers::new(&mut elements, &mut rasters, true),
            state,
            generation.snip.as_ref().expect("a held picture has a tool"),
            detail,
        );
    } else {
        // Snap preview (over windows, below bars/panels) is derived live from drag and pointer
        // rather than stored, so moving away clears it immediately and reloads cannot strand it.
        if let Some(target) = generation
            .drag
            .and_then(|drag| window_snap_target(state, drag))
        {
            push_window_snap_preview_on(&mut elements, pointer_grid, target.rectangle);
        }
        // A scrolling desktop marks the edges more columns stand beyond.
        push_scroll_edge_marks(&mut elements, state);
        // Resize mode marks the edges its arrows move and the size reached,
        // over its window and below every bar and panel.
        push_keyboard_resize_overlay(
            &mut SceneLayers::new(&mut elements, &mut rasters, detail.draws_labels_as_images()),
            state,
        );
        // Below every bar, menu, and panel composed after this, and above the
        // windows the whole list stands over.
        prints = push_window_title_bars(&mut elements, state, detail);
        // A window that is on its way stands over the windows that are here,
        // as it will when it arrives, and under the shell's own furniture.
        push_launch_placeholders(&mut elements, state, detail);
        push_remote_window_input(&mut elements, state);
        // Focus ring draws before shell bars/panels (covered by them and client popups) but after
        // title bars so neighboring window chrome cannot cut a gap across it; follows the window
        // during drags.
        push_focus_border(&mut elements, state);
        push_window_flourishes(&mut elements, state);
        // Draw desktop-tile hover here (4 elements) rather than in the cached desktop grid to avoid
        // re-sending all grid names on every pointer motion; suppressed under windows or desktop
        // menus.
        if !pointer_on_a_window(state) && generation.desktop_menu.is_none() {
            if let Some(tile) = desktop_tile_at(state).filter(|tile| desktop_tile_available(*tile))
            {
                skin::card(
                    &mut ScenePainter::solids(&mut elements, pointer_grid),
                    &shell_theme(),
                    area(tile.rectangle),
                    &desktop_tile_look(),
                    skin::State::REST.hovered(true),
                );
            }
        }
        // The name being typed on a tile stands with the grid rather than over
        // the shell: it is drawn where that tile's own label is, and every
        // panel the bar opens covers it exactly as it covers the label.
        if let Some(field) = desktop_rename_field(state) {
            if let Some(renaming) = desktop_rename() {
                push_desktop_rename(
                    &mut elements,
                    OutputGrid::of(state, field.output),
                    field,
                    &renaming.editor,
                    detail.draws_controls(),
                );
            }
        }
        // Read bar_entries and status_readings once outside the output loop so every
        // monitor's bar shows the exact same window list and service readings.
        let listed = bar_entries(state);
        let status = status_readings();
        for (index, output) in shell_outputs(state).into_iter().enumerate() {
            if state
                .displays
                .get(index)
                .is_some_and(|display| display.mirror_of.is_some())
            {
                continue;
            }
            if output.shows_bar() {
                let notices = push_bar(
                    SceneLayers::new(&mut elements, &mut rasters, true),
                    OutputGrid::of(state, index),
                    output,
                    state.pointer,
                    MenuButtonState {
                        armed: generation.menu_output == Some(index),
                        lift: generation
                            .float
                            .filter(|float| float.output == index)
                            .map_or(0.0, float_lift),
                    },
                    detail,
                    &BarReadings {
                        inlay_slots: state
                            .inlays
                            .iter()
                            .filter(|inlay| scene_plane.cuts_inlay_slots() && inlay.mapped)
                            .filter_map(|inlay| inlay.placement)
                            .collect(),
                        active_desktop: generation.desktop_shown_on(
                            state
                                .displays
                                .get(index)
                                .map(|display| display.name.as_str()),
                        ),
                        attention_desktops: std::array::from_fn(|desktop| {
                            virtual_desktop_attention_lit(&generation, desktop)
                        }),
                        clock: generation.clock,
                        frame_rate: state
                            .displays
                            .get(index)
                            .and_then(|display| generation.frame_rates.get(&display.name).copied()),
                        recording: recording_readout(state),
                        notification_unread: generation.notifications.unread(),
                        do_not_disturb: persistent_state(state).do_not_disturb,
                        notification_center: generation
                            .notification_center
                            .is_some_and(|center| center.output == index),
                        status: status.clone(),
                    },
                );
                push_window_buttons(
                    SceneLayers::new(&mut elements, &mut rasters, true),
                    OutputGrid::of(state, index),
                    index,
                    output,
                    state,
                    &listed,
                    detail,
                );
                push_bar_focus_seam(&mut elements, state, index, output);
                let start = elements.len();
                let (notice_trusted, microphone_slot) = notices.draw(
                    SceneLayers::new(&mut elements, &mut rasters, detail.draws_labels_as_images()),
                    OutputGrid::of(state, index),
                    output,
                    state.pointer,
                    detail,
                    &status,
                );
                if let Some(slot) = microphone_slot {
                    microphone_slots.push((index, slot));
                }
                if !notice_trusted.is_empty() {
                    if elements.len() > start {
                        notice_runs.push(start..elements.len());
                    }
                    if trusted.is_none() {
                        status_runs += notice_trusted.len();
                        trusted_runs.extend(notice_trusted);
                    }
                }
            }
        }
        // Window recovery cards sit below notifications, which sit below menus and modal tools;
        // the notification center and transient popups are mutually exclusive by construction.
        push_window_recovery_cards(&mut elements, state, detail);
        push_settling_question_shades(&mut elements, state);
        if let Some(layout) = notification_center_layout(state) {
            push_notification_center(&mut elements, state, &layout, detail);
            if let Some(opened) = open_notification_detail(state) {
                push_notification_detail(
                    SceneLayers::new(&mut elements, &mut rasters, detail.draws_labels_as_images()),
                    state,
                    &opened,
                    detail,
                );
            }
        } else {
            push_notification_personalities(&mut elements, state, PersonalitySide::Under);
            push_notification_popups(&mut elements, state, detail);
            push_notification_personalities(&mut elements, state, PersonalitySide::Over);
        }
        // A menu that has just closed is drawn leaving, under every one
        // still open.
        push_leaving_surfaces(&mut elements, &mut rasters, rungs, &state.outputs);
        if let Some((index, output)) = open_menu_output(state) {
            let (grid, pointer) = (OutputGrid::of(state, index), state.pointer);
            present_surface(
                ShellSurface::StartMenu(index),
                &mut elements,
                &mut rasters,
                rungs,
                &state.outputs,
                move |layers, detail| push_menu(layers, grid, output, pointer, detail),
            );
        }
        // Above the Start menu, because the pointer that opened it is standing
        // on it: the list is where a press goes for as long as it is up, and
        // what answers a press is what covers what it stands over.
        if let Some((index, layout)) = open_window_list(state) {
            let (grid, pointer) = (OutputGrid::of(state, index), state.pointer);
            present_surface(
                ShellSurface::WindowList(index),
                &mut elements,
                &mut rasters,
                rungs,
                &state.outputs,
                move |layers, detail| push_window_list(layers, grid, &layout, pointer, detail),
            );
        }
        if let Some((index, layout)) = open_window_menu(state) {
            let grid = OutputGrid::of(state, index);
            let lit = menu_row_at(&layout, state.pointer).map(|row| row.rectangle);
            present_surface(
                ShellSurface::WindowMenu(index),
                &mut elements,
                &mut rasters,
                rungs,
                &state.outputs,
                move |layers, detail| {
                    push_menu_panel(layers, grid, &layout, lit, detail.draws_controls())
                },
            );
        }
        if let Some((index, layout)) = open_tray_menu(state) {
            let (grid, pointer) = (OutputGrid::of(state, index), state.pointer);
            present_surface(
                ShellSurface::TrayMenu(index),
                &mut elements,
                &mut rasters,
                rungs,
                &state.outputs,
                move |layers, detail| {
                    push_tray_menu(
                        layers.solids,
                        grid,
                        &layout,
                        pointer,
                        detail.draws_controls(),
                    )
                },
            );
        }
        if let Some((index, layout)) = open_tray_overflow(state) {
            push_tray_overflow(
                &mut SceneLayers::new(&mut elements, &mut rasters, detail.draws_labels_as_images()),
                OutputGrid::of(state, index),
                &layout,
                state.pointer,
                detail,
            );
        }
        if let Some((index, layout)) = open_warning_window(state) {
            let _trusted = TrustedSurface::enter();
            let start = elements.len();
            let warnings = current_warnings();
            push_warning_window(
                &mut SceneLayers::new(&mut elements, &mut rasters, detail.draws_labels_as_images()),
                OutputGrid::of(state, index),
                &layout,
                &warnings,
                state.pointer,
                detail,
            );
            trusted_runs.push(TrustedRun::dark(start..elements.len()));
        }
        // Desktop context menu sits above all bar panels because it captures pointer
        // presses until an outside click dismisses it.
        if let Some((index, layout)) = open_desktop_menu(state) {
            let lit = desktop_menu_lit(state, &layout)
                .map(|row| layout.logical_rows[row].rectangle)
                .filter(|row| {
                    row.y >= layout.panel.y + menu_padding()
                        && row.bottom() <= layout.panel.bottom() - menu_padding()
                });
            let busy: Vec<Rect> = layout
                .rows
                .iter()
                .filter(|row| desktop_menu_action_busy(state, row.action))
                .map(|row| row.rectangle)
                .collect();
            let grid = OutputGrid::of(state, index);
            present_surface(
                ShellSurface::DesktopMenu(index),
                &mut elements,
                &mut rasters,
                rungs,
                &state.outputs,
                move |layers, detail| {
                    push_menu_panel(layers, grid, &layout, lit, detail.draws_controls());
                    for rectangle in &busy {
                        push_veil(layers.solids, grid, *rectangle, settling_veil_rgba(), true);
                    }
                },
            );
        }
        // The bar's own menu stands with the desktop's, and for the same
        // reason: it is what a press is going to for as long as it is up.
        if let Some((index, layout)) = open_bar_menu(state) {
            let lit = bar_menu_lit(state, &layout)
                .map(|row| layout.logical_rows[row].rectangle)
                .filter(|row| {
                    row.y >= layout.panel.y + menu_padding()
                        && row.bottom() <= layout.panel.bottom() - menu_padding()
                });
            let grid = OutputGrid::of(state, index);
            present_surface(
                ShellSurface::BarMenu(index),
                &mut elements,
                &mut rasters,
                rungs,
                &state.outputs,
                move |layers, detail| {
                    push_menu_panel(layers, grid, &layout, lit, detail.draws_controls())
                },
            );
        }
        // The menu a right press on a control opens to copy its text, where
        // the shell opened no menu of its own there.
        if let Some((index, layout, lit)) = shown_text::open_copy_menu(state) {
            let lit = layout.rows.first().filter(|_| lit).map(|row| row.rectangle);
            push_menu_panel(
                &mut SceneLayers::new(&mut elements, &mut rasters, detail.draws_labels_as_images()),
                OutputGrid::of(state, index),
                &layout,
                lit,
                detail.draws_controls(),
            );
        }
        // The status group's overflow, which is that same menu carrying the
        // entries a narrow bar had no room to show as buttons.
        if let Some((index, layout)) = open_status_menu(state) {
            let lit = status_menu_lit(state, &layout)
                .map(|row| layout.logical_rows[row].rectangle)
                .filter(|row| {
                    row.y >= layout.panel.y + menu_padding()
                        && row.bottom() <= layout.panel.bottom() - menu_padding()
                });
            let grid = OutputGrid::of(state, index);
            present_surface(
                ShellSurface::StatusMenu(index),
                &mut elements,
                &mut rasters,
                rungs,
                &state.outputs,
                move |layers, detail| {
                    push_menu_panel(layers, grid, &layout, lit, detail.draws_controls())
                },
            );
        }
        if let (Some((index, output)), Some(calendar)) =
            (calendar_output(state), generation.calendar)
        {
            let (grid, focus, clock, pointer) = (
                OutputGrid::of(state, index),
                generation.calendar_focus,
                generation.clock,
                state.pointer,
            );
            present_surface(
                ShellSurface::Calendar(index),
                &mut elements,
                &mut rasters,
                rungs,
                &state.outputs,
                move |layers, detail| {
                    push_calendar(
                        layers.solids,
                        grid,
                        output,
                        calendar,
                        focus,
                        clock,
                        pointer,
                        detail.draws_controls(),
                    );
                },
            );
        }
        push_time_settings(&mut elements, state, detail.draws_controls());
        if let (Some((index, output)), Some(settings)) =
            (settings_output(state), generation.settings.clone())
        {
            push_settings(
                &mut elements,
                OutputGrid::of(state, index),
                output,
                state,
                &settings,
                detail.draws_controls(),
            );
        }
        // Snipping tool sits above all panels and hardcodes images = true at every rung so live
        // drag
        // dimension text stays a small cached image instead of overflowing elements or shifting
        // layout on pointer motion.
        if let Some(snip) = generation.snip.as_ref() {
            trusted = Some((elements.len(), TrustedSurface::enter()));
            push_snip(
                SceneLayers::new(&mut elements, &mut rasters, true),
                state,
                snip,
                detail,
            );
        }
        // Switcher sits above all panels and relies on draws_labels_as_images so pointer-hover
        // row repaints redraw one textured quad per item instead of thousands of coverage rects.
        if let Some(view) = generation
            .switcher
            .as_ref()
            .and_then(|switcher| switcher_view(state, switcher))
        {
            push_switcher(
                &mut SceneLayers::new(&mut elements, &mut rasters, detail.draws_labels_as_images()),
                OutputGrid::of(state, view.output),
                &view,
                detail,
            );
        }
        // Draw recording outline last among shell art and at every detail level so nothing can hide
        // active capture; desktop-region outlines stay fixed while window outlines track canonical
        // stream identity.
        if let Some(region) = generation
            .recording
            .as_ref()
            .and_then(|recording| recording_outline(state, recording))
        {
            let _trusted = TrustedSurface::enter();
            let start = elements.len();
            push_recording_frame(
                &mut elements,
                grid_under(state, region),
                region,
                &state.outputs,
            );
            if elements.len() > start {
                notice_runs.push(start..elements.len());
                if trusted.is_none() {
                    trusted_runs.push(TrustedRun::dark(start..elements.len()));
                }
            }
        }
        if let Some(ShutdownState::Running(transaction)) = generation.shutdown.as_ref() {
            // A save dialog remains a normal focused application window
            // and a client popup still stands above this plane.
            trusted.get_or_insert_with(|| (elements.len(), TrustedSurface::enter()));
            if behind_prompt {
                push_session_scene(&mut elements, state);
            }
            push_shutdown_progress(
                &mut elements,
                state,
                transaction,
                session_end_directive,
                detail,
            );
        }
    }
    // OSK sits above shell panels and the lock prompt to type into them,
    // and is suppressed (trusted.is_none()) when a modal tool takes keyboard focus.
    if trusted.is_none()
        && generation.onscreen_keyboard_visible
        && onscreen_keyboard_available(state)
    {
        trusted = Some((elements.len(), TrustedSurface::enter()));
    }
    push_onscreen_keyboard(&mut elements, &mut rasters, state, detail);
    // The caption one status button raises while the pointer rests on it. It
    // stands over the windows the bar is drawn on, and under everything the
    // keys below put on the screen.
    if !held_picture && detail.draws_controls() {
        for (index, layout) in side_recording_notes(state)
            .into_iter()
            .chain(status_tip_layout(state))
        {
            let start = elements.len();
            let tip_guard = layout.protected.then(TrustedSurface::enter);
            if layout.protected {
                shown_text::record_dialog(layout.panel, start);
            }
            push_status_tip(
                &mut SceneLayers::new(&mut elements, &mut rasters, detail.draws_labels_as_images()),
                OutputGrid::of(state, index),
                layout,
            );
            if tip_guard.is_some() {
                notice_runs.push(start..elements.len());
            }
            if trusted.is_none() && tip_guard.is_some() {
                status_runs += 1;
                trusted_runs.push(TrustedRun::dark(start..elements.len()));
            }
        }
    }
    // Hardware/volume key notices draw over everything including the lock curtain
    // (because those keys still act while locked) and are mutually exclusive.
    if !held_picture {
        if let Some(notice) = generation.volume {
            if let Some(output) = shell_outputs(state).get(notice.output).copied() {
                let start = elements.len();
                push_volume_notice(
                    &mut SceneLayers::new(
                        &mut elements,
                        &mut rasters,
                        detail.draws_labels_as_images(),
                    ),
                    OutputGrid::of(state, notice.output),
                    output,
                    notice,
                    detail.draws_controls(),
                );
                notice_runs.push(start..elements.len());
            }
        }
        if let Some(notice) = generation.feedback.as_ref() {
            if let Some(output) = shell_outputs(state).get(notice.output).copied() {
                if matches!(
                    notice.kind,
                    FeedbackKind::Microphone(_)
                        | FeedbackKind::Dictation(_)
                        | FeedbackKind::QuestionWaiting { .. }
                ) {
                    trusted.get_or_insert_with(|| (elements.len(), TrustedSurface::enter()));
                }
                let start = elements.len();
                push_feedback_notice(
                    &mut SceneLayers::new(
                        &mut elements,
                        &mut rasters,
                        detail.draws_labels_as_images(),
                    ),
                    OutputGrid::of(state, notice.output),
                    output,
                    notice,
                    detail.draws_controls(),
                );
                notice_runs.push(start..elements.len());
            }
        }
    }
    // A resize zone exists only while unlocked; its affordance tops the scene.
    if let Some(edges) = resize_zone {
        push_resize_affordance(
            &mut elements,
            pointer_grid,
            state.pointer,
            edges,
            &state.outputs,
        );
    }
    push_autoscroll_anchor(&mut elements, state);
    // Camera and microphone checks need the real bar and panel geometry,
    // even when the keyboard is on top. Their painters enter their own
    // built-in scopes after deciding which surfaces to show.
    let mut trusted_from = trusted.map(|(start, _)| start);
    let notices = elements.len();
    push_power_notice(&mut elements, state);
    let deferred_signs = generation.authentication.is_some()
        || display_confirmation_visible(state)
        || program_question_veiled(state);
    if !deferred_signs {
        push_camera_awareness(
            &mut SceneLayers::new(&mut elements, &mut rasters, detail.draws_labels_as_images()),
            state,
        );
    }
    let status_only = status_runs > 0
        && status_runs == trusted_runs.len()
        && trusted_from.is_none()
        && generation.recording.is_none()
        && elements.len() == notices;
    notice_runs.push(notices..elements.len());
    if elements.len() != notices || !trusted_runs.is_empty() {
        // Keep later overlays, including keyboard focus, protected too.
        trusted_from.get_or_insert(notices);
    }
    SceneComposition {
        dwell_controller: None,
        decorations: Vec::new(),
        trusted_runs,
        prints,
        trusted_from,
        notice_runs,
        private_overlay: false,
        status_only,
        elements,
        rasters,
        primitives: sink.map(PrimitiveSink::close).unwrap_or_default(),
        placements: placements.close(),
        placing: true,
        drawn: Vec::new(),
        microphone_slots,
        output_veils: None,
    }
}

/// Draws host portal prompts over everything after capture_scene is copied, so consent/session
/// controls appear on scanout but never in monitor-capture frames (sharing indicators are drawn
/// earlier by overlay_portals).
pub(super) fn push_portal_shell(scene: &mut SceneLayers<'_>, state: &DesktopState) {
    if curtain_modal_active(state, &generation_state(state)) {
        return;
    }
    let elements = &mut *scene.solids;
    push_color_picker(elements, state);
    push_keyboard_capture(elements, state);
    if let Some(p) = generation_state(state).portal_print.as_ref() {
        if print_visible(state, p) {
            push_print_dialog(elements, state, p);
        }
    }
    push_shortcut_prompt(elements, state);
    if let Some(picker) = generation_state(state).portal_picker.as_ref() {
        push_portal_picker(elements, state, picker);
    }
    if let Some(wallpaper) = generation_state(state).portal_wallpaper.as_ref() {
        portal_wallpaper::push_card(elements, state, wallpaper);
    }
    push_camera_consent(elements, state);
    push_background_consent(elements, state);
    push_launcher_consent(elements, state);
}

pub(super) fn portal_picker_title(picker: &PortalPicker) -> &'static str {
    match picker.purpose {
        PortalPickerPurpose::ScreenCast { .. } => "Share a screen or window",
        PortalPickerPurpose::RemoteDesktop { .. } => "Allow remote assistance",
        PortalPickerPurpose::Screenshot => "Take a screenshot",
    }
}

pub(super) fn portal_picker_confirm_label(picker: &PortalPicker) -> &'static str {
    match picker.purpose {
        PortalPickerPurpose::ScreenCast { .. } | PortalPickerPurpose::RemoteDesktop { .. }
            if picker.remember.is_some() =>
        {
            "Share and remember"
        }
        PortalPickerPurpose::ScreenCast { .. } => "Share",
        PortalPickerPurpose::RemoteDesktop { .. } => "Allow control",
        PortalPickerPurpose::Screenshot => "Take screenshot",
    }
}

pub(super) fn portal_picker_chosen(picker: &PortalPicker) -> Vec<&PortalSourceChoice> {
    picker
        .selected
        .iter()
        .chain(&picker.additional_selected)
        .collect()
}

/// Whether the picker's grant button can be pressed: something is chosen and
/// every chosen source still exists, because sharing is granted for the whole
/// chosen set or not at all.
pub(super) fn portal_picker_confirm_armed(state: &DesktopState, picker: &PortalPicker) -> bool {
    if portal_question_settle_wait(state).is_some() {
        return false;
    }
    if matches!(picker.purpose, PortalPickerPurpose::RemoteDesktop { .. })
        && picker.allowed_types == 0
    {
        return true;
    }
    let chosen = portal_picker_chosen(picker);
    !chosen.is_empty()
        && chosen
            .iter()
            .all(|choice| portal_source(state, choice).is_some())
}

/// What the grant button says: how many sources a press shares when the
/// request may share more than one, so the press says what it grants.
pub(super) fn portal_picker_confirm_text(state: &DesktopState, picker: &PortalPicker) -> String {
    let chosen = portal_picker_chosen(picker).len();
    if portal_picker_allows_multiple(state, picker) && chosen > 1 {
        format!("Share {chosen} sources")
    } else {
        portal_picker_confirm_label(picker).to_owned()
    }
}

/// The line above the cards: which part of a long list is shown, and what is
/// chosen that cannot be seen on this page or no longer exists.
pub(super) fn portal_picker_summary(
    state: &DesktopState,
    picker: &PortalPicker,
    layout: &PortalPickerLayout,
) -> Option<String> {
    let mut parts = Vec::new();
    let paged = layout.source_count > layout.cards.len();
    if paged {
        let first = layout.first_source + 1;
        let last = (layout.first_source + layout.cards.len()).min(layout.source_count);
        parts.push(format!("Sources {first}–{last} of {}", layout.source_count));
    }
    let chosen = portal_picker_chosen(picker);
    if portal_picker_allows_multiple(state, picker) && !chosen.is_empty() {
        let elsewhere = chosen
            .iter()
            .filter(|choice| !layout.cards.iter().any(|card| card.choice == ***choice))
            .count();
        parts.push(if elsewhere > 0 {
            format!("{} chosen, {elsewhere} on other pages", chosen.len())
        } else {
            format!("{} chosen", chosen.len())
        });
    }
    let gone = chosen
        .iter()
        .filter(|choice| portal_source(state, choice).is_none())
        .count();
    if gone == 1 {
        parts.push("1 chosen source is no longer available".to_owned());
    } else if gone > 1 {
        parts.push(format!("{gone} chosen sources are no longer available"));
    }
    if paged {
        parts.push("scroll for more".to_owned());
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

pub(super) const PORTAL_PICKER_CHOSEN_MARK: &str = "Chosen";

pub(super) const PORTAL_PICKER_DRAW: WidgetSite = widget_site!(Draw);
pub(super) fn push_portal_picker(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    picker: &PortalPicker,
) {
    let Some(layout) = portal_picker_layout(state, picker) else {
        return;
    };
    push_unique_output_veils(elements, state, portal_veil_rgba(), true);
    // Every chosen source is outlined where it stands, not only the first:
    // the frames are what the person checks before granting the whole set.
    for choice in portal_picker_chosen(picker) {
        let selected = match choice {
            PortalSourceChoice::Monitor { display } => state
                .displays
                .iter()
                .zip(&state.outputs)
                .find(|(candidate, _)| candidate.name == *display)
                .map(|(_, output)| *output),
            PortalSourceChoice::Window { window } => state
                .windows
                .iter()
                .find(|candidate| candidate.id == *window)
                .map(|window| window.rectangle),
        };
        if let Some(selected) = selected {
            // Three frames one edge apart rather than one three edges deep,
            // so high contrast still reads each of them as an edge.
            let grid = grid_under(state, selected);
            for inset in 0..3 {
                let rectangle = Rect {
                    x: selected.x + inset,
                    y: selected.y + inset,
                    width: (selected.width - 2 * inset).max(1),
                    height: (selected.height - 2 * inset).max(1),
                };
                push_capture_outline(
                    elements,
                    grid,
                    rectangle,
                    edge_width(),
                    portal_selected_rgba(),
                    &state.outputs,
                );
            }
        }
    }

    let grid = OutputGrid::of(state, layout.output);
    let theme = shell_theme();
    skin::dialog(
        &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
        &theme,
        area(layout.panel),
        &panel_look(),
    );
    let title = portal_picker_title(picker);
    push_text(
        elements,
        grid,
        heading_font(),
        &fitted_text(
            heading_font(),
            title,
            (layout.panel.width - 2 * PORTAL_PANEL_PADDING).max(1),
        ),
        layout.panel.x + PORTAL_PANEL_PADDING,
        layout.panel.y + PORTAL_PANEL_PADDING,
        text_rgba(),
    );
    let multiple = portal_picker_allows_multiple(state, picker);
    let explanation = match picker.purpose {
        PortalPickerPurpose::ScreenCast { .. } if picker.remember.is_some() => format!(
            "{} wants to share the displays you choose now and later without asking.",
            picker.application_id
        ),
        // Remembered remote assistance is the display's picture alone.
        PortalPickerPurpose::RemoteDesktop { .. } if picker.remember.is_some() => format!(
            "{} wants to share a display now and later without asking, never control.",
            picker.application_id
        ),
        PortalPickerPurpose::ScreenCast { .. } if multiple => format!(
            "{} wants to view or record the sources you choose. Choose one or more.",
            picker.application_id
        ),
        PortalPickerPurpose::ScreenCast { .. } => format!(
            "{} wants to view or record the source you choose.",
            picker.application_id
        ),
        PortalPickerPurpose::RemoteDesktop { .. } => format!(
            "{} wants desktop keyboard/mouse control. Local input stops it.",
            picker.application_id
        ),
        PortalPickerPurpose::Screenshot => {
            format!("{} wants to take a screenshot.", picker.application_id)
        }
    };
    let header_width = (layout.panel.width - 2 * PORTAL_PANEL_PADDING).max(1);
    let explanation_y = layout.panel.y + PORTAL_PANEL_PADDING + body_font().line_height + 7;
    push_text(
        elements,
        grid,
        detail_font(),
        &fitted_text(detail_font(), &explanation, header_width),
        layout.panel.x + PORTAL_PANEL_PADDING,
        explanation_y,
        start_detail_rgba(),
    );
    // Highlight and wrap (never truncate) picker.origin: application_id can be generic or
    // shared across launches, so the full origin path is what lets the user verify the requester.
    if let Some(origin) = picker.origin.as_ref() {
        for (index, line) in portal_origin_lines(origin, header_width)
            .into_iter()
            .enumerate()
        {
            push_text(
                elements,
                grid,
                detail_font(),
                &line,
                layout.panel.x + PORTAL_PANEL_PADDING,
                explanation_y
                    + detail_font().line_height
                    + 3
                    + i32::try_from(index).expect("bounded origin line count fits i32")
                        * detail_font().line_height,
                text_rgba(),
            );
        }
    }
    if let Some(page) = portal_picker_summary(state, picker, &layout) {
        push_text(
            elements,
            grid,
            detail_font(),
            &fitted_text(
                detail_font(),
                &page,
                (layout.panel.width - 2 * PORTAL_PANEL_PADDING).max(1),
            ),
            layout.panel.x + PORTAL_PANEL_PADDING,
            layout.panel.y + PORTAL_PICKER_HEADER - detail_font().line_height - 2,
            start_detail_rgba(),
        );
    }

    let chosen = portal_picker_chosen(picker);
    // While the question settles its cards and grant stand inactive, as an
    // unavailable card does: a press meanwhile is swallowed.
    let settled = portal_question_settle_wait(state).is_none();
    let mark_rgba = if settled {
        text_rgba()
    } else {
        menu_disabled_text_rgba()
    };
    for card in &layout.cards {
        let selected = chosen.contains(&&card.choice);
        let hovered = card.rectangle.contains(state.pointer);
        skin::card(
            &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
            &theme,
            area(card.rectangle),
            &source_card_look(selected),
            skin::State::REST.selected(selected).hovered(hovered),
        );
        push_mark_plate(elements, grid, card.preview, panel_inset_rgba());
        push_mark_frame(elements, grid, card.preview, mark_rgba);
        match card.choice {
            PortalSourceChoice::Monitor { .. } => {
                push_mark_plate(
                    elements,
                    grid,
                    Rect {
                        x: card.preview.x + card.preview.width / 4,
                        y: card.preview.bottom() - 5,
                        width: card.preview.width / 2,
                        height: 2,
                    },
                    mark_rgba,
                );
            }
            PortalSourceChoice::Window { .. } => {
                push_mark_plate(
                    elements,
                    grid,
                    Rect {
                        x: card.preview.x + 4,
                        y: card.preview.y + 4,
                        width: (card.preview.width - 8).max(1),
                        height: 5.min(card.preview.height.max(1)),
                    },
                    panel_edge_rgba(),
                );
            }
        }
        let label_x = card.preview.right() + PORTAL_PICKER_GAP + 4;
        // A request that may share several sources marks each chosen card in
        // words as well as in its face, since the face alone reads as the
        // one card the keyboard or the pointer is on.
        let mut label_end = card.rectangle.right() - PORTAL_PICKER_GAP;
        if multiple && selected {
            let mark_width = text_width(detail_font(), PORTAL_PICKER_CHOSEN_MARK);
            push_text(
                elements,
                grid,
                detail_font(),
                PORTAL_PICKER_CHOSEN_MARK,
                label_end - mark_width,
                card.rectangle.y + (card.rectangle.height - detail_font().line_height) / 2,
                mark_rgba,
            );
            label_end -= mark_width + PORTAL_PICKER_GAP;
        }
        push_text(
            elements,
            grid,
            body_font(),
            &fitted_text(body_font(), &card.label, (label_end - label_x).max(1)),
            label_x,
            card.rectangle.y + (card.rectangle.height - body_font().line_height) / 2,
            if card.available && settled {
                text_rgba()
            } else {
                menu_disabled_text_rgba()
            },
        );
    }

    let confirm = portal_picker_confirm_text(state, picker);
    for (rectangle, label, armed) in [
        (layout.cancel, "Cancel", false),
        (
            layout.confirm,
            confirm.as_str(),
            portal_picker_confirm_armed(state, picker),
        ),
    ] {
        // A button that cannot be pressed yet keeps its resting face whatever
        // the pointer does; one that can is lit in the accent until the
        // pointer lights it further.
        skin::button(
            &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
            &theme,
            area(rectangle),
            &armed_button_look(),
            skin::State::REST
                .disabled(!armed)
                .hovered(rectangle.contains(state.pointer)),
        );
        let label = fitted_text(body_font(), label, (rectangle.width - 12).max(1));
        push_text(
            elements,
            grid,
            body_font(),
            &label,
            rectangle.x + (rectangle.width - text_width(body_font(), &label)) / 2,
            rectangle.y + (rectangle.height - body_font().line_height) / 2,
            if armed || rectangle == layout.cancel {
                text_rgba()
            } else {
                menu_disabled_text_rgba()
            },
        );
    }
}

/// Draws active sharing/remote-control plates; over SeedDesk prompts and veiled questions they
/// render as signs only (no app names or Stop button) so app-chosen text cannot spoof a host
/// prompt.
pub(super) fn push_portal_indicators(scene: &mut SceneLayers<'_>, state: &DesktopState) {
    for row in portal_indicator_rows(state) {
        let Some(output) = row.output.index(state) else {
            continue;
        };
        let grid = OutputGrid::of(state, output);
        let theme = shell_theme();
        let has_stop = row.stop.width > 0;
        // The dialog painter marks this decision for the renderer, even
        // when the indicator is the only protected surface on this display.
        skin::dialog(
            &mut ScenePainter::layers(scene, grid).claiming(Claim::Ground),
            &theme,
            area(row.rectangle),
            &plate_look(
                portal_indicator_rgba(),
                if row.available {
                    recording_rgba()
                } else {
                    menu_disabled_text_rgba()
                },
                Rounding::Medium,
                Lift::Popup,
            ),
        );
        if has_stop {
            skin::button(
                &mut ScenePainter::layers(scene, grid).claiming(Claim::Ground),
                &theme,
                area(row.stop),
                &stop_button_look(),
                skin::State::REST.hovered(row.available && row.stop.contains(state.pointer)),
            );
        }
        let text_limit = if has_stop {
            (row.stop.x - row.rectangle.x - 18).max(1)
        } else {
            (row.rectangle.width - 22).max(1)
        };
        let label = fitted_text(detail_font(), &row.label, text_limit);
        push_solid(
            scene.solids,
            Rect {
                x: row.rectangle.x + 6,
                y: row.rectangle.y + (row.rectangle.height - 8) / 2,
                width: 8,
                height: 8,
            },
            if row.available {
                recording_rgba()
            } else {
                menu_disabled_text_rgba()
            },
            false,
        );
        push_label(
            scene,
            grid,
            detail_font(),
            &label,
            row.rectangle.x + 18,
            row.rectangle.y + (row.rectangle.height - detail_font().line_height) / 2,
            if row.available {
                text_rgba()
            } else {
                menu_disabled_text_rgba()
            },
        );
        if has_stop {
            let stop = fitted_text(detail_font(), "Stop", (row.stop.width - 8).max(1));
            push_label(
                scene,
                grid,
                detail_font(),
                &stop,
                row.stop.x + (row.stop.width - text_width(detail_font(), &stop)) / 2,
                row.stop.y + (row.stop.height - detail_font().line_height) / 2,
                if row.available {
                    text_rgba()
                } else {
                    menu_disabled_text_rgba()
                },
            );
        }
    }
}

/// Draws the translucent snap target with a crisp edge. Neither part claims
/// the pointer: the title-bar grab already owns the drag, and the release must
/// keep reaching that grab wherever the preview stands.
pub(super) fn push_window_snap_preview_on(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    rectangle: Rect,
) {
    skin::card(
        &mut ScenePainter::solids(elements, grid).clipped_to(&[grid.output]),
        &shell_theme(),
        area(rectangle),
        &snap_preview_look(),
        skin::State::REST,
    );
}

/// [`push_window_snap_preview_on`] on a display at its designed scale, as the
/// style gallery's fixtures draw it against this revision and older ones: a
/// plain preview is the same rectangles on any grid.
#[cfg(test)]
pub(super) fn push_window_snap_preview(elements: &mut Vec<SolidSceneElement>, rectangle: Rect) {
    push_window_snap_preview_on(
        elements,
        OutputGrid {
            output: rectangle,
            scale_percent: 100,
        },
        rectangle,
    );
}

/// Where a themed window meets the bar exactly, continue the ring in
/// the bar's inner trim. The bar still covers a window placed under it.
/// Neither a glow nor a hit target should extend over the bar's controls.
fn push_bar_focus_seam(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    index: usize,
    output: ShellOutput,
) {
    let Some(window) = state.focused_window.and_then(|id| {
        state
            .windows
            .iter()
            .find(|w| w.id == id && w.mapped && w.presentation.shown)
    }) else {
        return;
    };
    let bar = bar_rect(output);
    let r = window.rectangle;
    let inner = match output.edge {
        BarEdge::Bottom if r.bottom() == bar.y => BarEdge::Top,
        BarEdge::Top if r.y == bar.bottom() => BarEdge::Bottom,
        BarEdge::Left if r.x == bar.right() => BarEdge::Right,
        BarEdge::Right if r.right() == bar.x => BarEdge::Left,
        _ => return,
    };
    let theme = shell_theme();
    if theme.name == seeddesk_ui::appearance::theme::ORIGINAL_NAME
        || window_fills_its_screen(state, window)
        || window_moving(state, window.id)
    {
        return;
    }
    let trim = inner.strip(bar, focus_border_width().min(2));
    skin::focus_border(
        &mut ScenePainter::solids(elements, OutputGrid::of(state, index)).clipped_to(&[trim]),
        &theme,
        area(r),
        focus_border_width(),
        &skin::Look {
            glow: None,
            ..focus_ring_look()
        },
    );
}

/// Focus ring draws outside the window (preserving client pixels) and above other windows' title
/// bars to
/// avoid gaps; skips unshown windows because the broker focuses windows before their first buffer
/// commit.
pub(super) fn push_focus_border(elements: &mut Vec<SolidSceneElement>, state: &DesktopState) {
    let Some(window) = state.focused_window.and_then(|focused| {
        state
            .windows
            .iter()
            .find(|window| window.id == focused && window.mapped && window.presentation.shown)
    }) else {
        return;
    };
    if window_fills_its_screen(state, window) {
        return;
    }
    // A moving window's ring went into the run its title bar moves as.
    if RING_IN_CHROME_RUN.with(std::cell::Cell::get) == Some(window.id) {
        return;
    }
    let run = begin_chrome_run(elements, state, window.id);
    let from = elements.len();
    push_window_ring(elements, state, window, run.is_none());
    match run {
        Some(run) => end_chrome_run(elements, run, state, window.id),
        None => present_window_chrome(elements, from, state, window.id),
    }
}

thread_local! {
    static RING_IN_CHROME_RUN: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// The ring round `window`, which holds the keyboard. One laid out at its
/// window's presentation as moved solids (`as_solids`) stays among them.
fn push_window_ring(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    window: &DesktopWindow,
    as_solids: bool,
) {
    let _moving = (as_solids && window_moving(state, window.id)).then(MovingChromeScope::enter);
    let theme = shell_theme();
    let look = focus_ring_look();
    let reach = focus_border_width();
    // Corner medallions (Vitrail) reach up to (reach * 3 + 3).clamp(10, 14)
    // outside `window` and cast a minimum 4 px blur whenever a glow is present.
    let glow = look.glow.map_or(0, |glow| glow_extent(glow).max(9));
    let margin = reach.max((reach * 3 + 3).clamp(10, 14)) + glow;
    let bounds = Rect {
        x: window.rectangle.x.saturating_sub(margin),
        y: window.rectangle.y.saturating_sub(margin),
        width: window
            .rectangle
            .width
            .saturating_add(margin.saturating_mul(2)),
        height: window
            .rectangle
            .height
            .saturating_add(margin.saturating_mul(2)),
    };
    for (output_index, output) in distinct_outputs(state) {
        if rectangle_intersection(bounds, output).is_none() {
            continue;
        }
        skin::focus_border(
            &mut ScenePainter::solids(elements, OutputGrid::of(state, output_index))
                .clipped_to(&[output]),
            &theme,
            area(window.rectangle),
            reach,
            &look,
        );
    }
}

pub(super) const TITLE_BAR_DRAW: WidgetSite = widget_site!(Draw);

/// Draws window title bars below shell panels and the focus ring, clipped per-output (required
/// when spanning unlike display scales) and by windows above to match title_bar_at hit-testing.
pub(super) fn push_window_title_bars(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    detail: SceneDetail,
) -> kinegram::Slots {
    let mut prints = kinegram::Slots::default();
    // Which control is lit is asked of the desktop once, the same way a press
    // is: a control the pointer stands on is a control the pointer could press
    // it, and a bar under another window is neither.
    let under_pointer = title_bar_at(state);
    RING_IN_CHROME_RUN.with(|ring| ring.set(None));
    for (index, window) in state.windows.iter().enumerate() {
        if !window.mapped || !window.presentation.shown {
            continue;
        }
        let lit = under_pointer
            .filter(|(hovered, _)| *hovered == window.id)
            .and_then(|(_, control)| control);
        // Each window stands over the desktop's names and the title bars of
        // the windows under it, its own bar first and then its contents: the
        // text under it is not the text a press there reaches.
        if let Some(bar) = window_title_bar(window) {
            shown_text::cover(bar, elements.len());
        }
        // A window growing to fill its screen, or going back, first holds
        // where it stood: the chrome it wore there stands there meanwhile.
        if let Some(held) = held_window(state, window.id) {
            push_title_bar_of(
                (elements, &mut prints),
                state,
                index,
                &held,
                None,
                detail,
                true,
            );
        }
        push_title_bar_of(
            (elements, &mut prints),
            state,
            index,
            window,
            lit,
            detail,
            false,
        );
        shown_text::cover(
            window.presentation.frame.inset(window.rectangle),
            elements.len(),
        );
    }
    prints
}

fn push_title_bar_of(
    (elements, prints): (&mut Vec<SolidSceneElement>, &mut kinegram::Slots),
    state: &DesktopState,
    index: usize,
    window: &DesktopWindow,
    lit: Option<TitleControl>,
    detail: SceneDetail,
    held: bool,
) {
    {
        let Some(bar) = window_title_bar(window) else {
            return;
        };
        let spans = title_bar_spans(state, index, bar);
        if spans.is_empty() {
            return;
        }
        let cast = title_bar_cast(state, index, window, bar);
        // A window on its way hands its chrome to the broker as one run on
        // its own track, its ring with it, which moves at every refresh the
        // window does.
        let run = if held {
            begin_held_chrome_run(elements)
        } else {
            begin_chrome_run(elements, state, window.id)
        };
        let mut plate = kinegram::Plate::default();
        for (output_index, output) in state.outputs.iter().copied().enumerate() {
            let visible = spans_on(output, cast.as_deref().unwrap_or(&spans));
            if visible.is_empty() {
                continue;
            }
            // Cuttable bars send shaped plates to the broker, while moving bars without a chrome
            // run fall
            // back to MovingChromeScope solids alongside the focus ring; non-cuttable spans enter
            // ClippedSkinScope.
            let as_solids = run.is_none() && window_moving(state, window.id);
            let _moving = as_solids.then(MovingChromeScope::enter);
            let _clipped = (!cuttable(&visible)).then(ClippedSkinScope::enter);
            let from = elements.len();
            let grid = OutputGrid::of(state, output_index);
            let spare =
                push_window_title_bar(elements, grid, state, window, (bar, &visible), lit, detail);
            clip_elements_from(elements, from, &visible);
            if let Some(strip) = spare.filter(|_| {
                !held
                    && run.is_none()
                    && !as_solids
                    && !state.outputs[..output_index].contains(&output)
            }) {
                plate.place(state, window, grid, strip, &spans, elements.len());
            }
            if run.is_none() {
                if held {
                    present_held_chrome(elements, from, state, window.id);
                } else {
                    present_window_chrome(elements, from, state, window.id);
                }
            }
        }
        prints.admit(plate);
        let ringed =
            state.focused_window == Some(window.id) && !window_fills_its_screen(state, window);
        match run {
            Some(run) if held => {
                if ringed {
                    push_window_ring(elements, state, window, false);
                }
                end_held_chrome_run(elements, run, window.id);
            }
            Some(run) => {
                if ringed {
                    push_window_ring(elements, state, window, false);
                    RING_IN_CHROME_RUN.with(|ring| ring.set(Some(window.id)));
                }
                end_chrome_run(elements, run, state, window.id);
            }
            None if held && ringed => {
                let from = elements.len();
                push_window_ring(elements, state, window, true);
                present_held_chrome(elements, from, state, window.id);
            }
            None => {}
        }
    }
}

/// Only a frame casting a shadow or glow needs extended spans beyond
/// the title bar. Keep its own content and the windows above clear.
fn title_bar_cast(
    state: &DesktopState,
    index: usize,
    window: &DesktopWindow,
    bar: Rect,
) -> Option<Vec<Rect>> {
    let reach = title_bar_look()
        .shaped(area(bar), skin::State::REST)
        .map_or(0, |shaped| glow_reach(&shaped));
    if reach == 0 {
        return None;
    }
    let content = window.presentation.frame.inset(window.rectangle);
    Some(
        title_bar_spans(
            state,
            index,
            Rect {
                x: bar.x - reach,
                y: bar.y - reach,
                width: bar.width + 2 * reach,
                height: bar.height + 2 * reach,
            },
        )
        .into_iter()
        .flat_map(|span| subtract_rectangle(span, content))
        .collect(),
    )
}

fn spans_on(output: Rect, spans: &[Rect]) -> Vec<Rect> {
    spans
        .iter()
        .filter_map(|span| rectangle_intersection(*span, output))
        .collect()
}

/// Every output with its index, one mirroring another left out: it names the
/// rectangle its source already names, and shows what stands there.
pub(super) fn distinct_outputs(state: &DesktopState) -> impl Iterator<Item = (usize, Rect)> + '_ {
    state
        .outputs
        .iter()
        .copied()
        .enumerate()
        .filter(|(index, output)| !state.outputs[..*index].contains(output))
}

/// Draws agent-controlled window frames clipped to unobscured regions and once per
/// spanned display's grid (windows may straddle displays or extend off-screen).
fn push_remote_window_input(elements: &mut Vec<SolidSceneElement>, state: &DesktopState) {
    for input in &state.remote_input {
        let Some((index, window)) = state.windows.iter().enumerate().find(|(_, window)| {
            window.id == input.window && window.mapped && window.presentation.shown
        }) else {
            continue;
        };
        let spans = title_bar_spans(state, index, window.rectangle);
        let color = if input.paused {
            remote_control_paused_rgba()
        } else {
            remote_input_rgba(input)
        };
        let _clipped = ClippedSkinScope::enter();
        for (output_index, output) in distinct_outputs(state) {
            let visible = spans_on(output, &spans);
            if visible.is_empty() {
                continue;
            }
            let from = elements.len();
            skin::card(
                &mut ScenePainter::solids(elements, OutputGrid::of(state, output_index)),
                &shell_theme(),
                area(window.rectangle),
                &outline_look(color),
                skin::State::REST,
            );
            clip_elements_from(elements, from, &visible);
        }
    }
}

/// Half of the foreground's element limit reserved for microphone notice copies
/// before dropping the microphone symbol and keeping backing, hover, dot and
/// settling veil.
const MICROPHONE_COPY_BUDGET: usize = 4096;

#[cfg(test)]
thread_local! {
    static MICROPHONE_COPY_BUDGET_OVERRIDE: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn with_microphone_copy_budget<T>(budget: usize, run: impl FnOnce() -> T) -> T {
    struct Reset(Option<usize>);
    impl Drop for Reset {
        fn drop(&mut self) {
            MICROPHONE_COPY_BUDGET_OVERRIDE.with(|cell| cell.set(self.0));
        }
    }
    let previous = MICROPHONE_COPY_BUDGET_OVERRIDE.with(|cell| cell.replace(Some(budget)));
    let _reset = Reset(previous);
    run()
}

fn microphone_copy_budget() -> usize {
    #[cfg(test)]
    if let Some(limit) = MICROPHONE_COPY_BUDGET_OVERRIDE.with(std::cell::Cell::get) {
        return limit;
    }
    MICROPHONE_COPY_BUDGET
}

/// Builds the complete foreground plane in front-to-back order: copies of the
/// finished bar microphone notices first (frontmost) on the Chrome plane,
/// followed by remote agents' pointers, truncated to [`MAX_CURSOR_SPANS`].
pub(super) fn compose_foreground(
    state: &DesktopState,
    scene: &SceneComposition,
) -> Vec<SolidSceneElement> {
    let mut foreground = if state.appearance.scene_plane == ScenePlane::Chrome {
        let mut copies = microphone_notice_foreground_copies(state, scene, true);
        if copies.len() > microphone_copy_budget() {
            copies = microphone_notice_foreground_copies(state, scene, false);
        }
        copies
    } else {
        Vec::new()
    };
    foreground.extend(remote_window_cursors(state));
    foreground.truncate(MAX_CURSOR_SPANS);
    foreground
}

fn rect_intersection(a: Rect, b: Rect) -> Option<Rect> {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let right = a.right().min(b.right());
    let bottom = a.bottom().min(b.bottom());
    (x < right && y < bottom).then_some(Rect {
        x,
        y,
        width: right - x,
        height: bottom - y,
    })
}

fn microphone_notice_foreground_copies(
    state: &DesktopState,
    scene: &SceneComposition,
    include_mark: bool,
) -> Vec<SolidSceneElement> {
    let mut copies = Vec::new();
    for &(output_index, slot) in &scene.microphone_slots {
        let Some(&output) = state.outputs.get(output_index) else {
            continue;
        };
        let Some(clip) = rect_intersection(slot.slot, output) else {
            continue;
        };
        let grid = OutputGrid::of(state, output_index);
        let mut ranges = Vec::from_iter(slot.bar_ground);
        if include_mark {
            ranges.push((slot.before_backing, slot.end));
        } else {
            ranges.push((slot.before_backing, slot.before_mark));
            ranges.push((slot.before_dot, slot.end));
        }
        // The bar's sheen and a rounded or cut hover highlight are placed
        // boxes, which stand in neither list a copy is taken from.
        let has_placed_boxes = scene.placements.boxes.iter().any(|placed| {
            ranges
                .iter()
                .any(|&range| box_in_range(placed, grid, range))
                && scene_within(placed.value.shape.rectangle, clip).is_some()
        });
        let mut slot_elements = Vec::new();
        if has_placed_boxes {
            slot_elements = rasterize_scene_ranges(scene, grid, clip, &ranges);
        } else {
            for (start, end) in ranges {
                copy_scene_range(&mut slot_elements, scene, grid, clip, start, end);
            }
        }
        if let Some(veils) = &scene.output_veils {
            for solid in &scene.elements[veils.clone()] {
                push_copied_solid(&mut slot_elements, solid, clip);
            }
        }
        slot_elements.reverse();
        copies.extend(slot_elements);
    }
    copies
}

fn copy_scene_range(
    out: &mut Vec<SolidSceneElement>,
    scene: &SceneComposition,
    grid: OutputGrid,
    clip: Rect,
    start: SlotPosition,
    end: SlotPosition,
) {
    let rasters = &scene.rasters[start.rasters..end.rasters];
    let mut raster_index = 0;
    for (offset, solid) in scene.elements[start.solids..end.solids].iter().enumerate() {
        let solid_index = start.solids + offset;
        while raster_index < rasters.len() && rasters[raster_index].solids_behind < solid_index {
            raster_index += 1;
        }
        while raster_index < rasters.len() && rasters[raster_index].solids_behind == solid_index {
            push_copied_raster(out, &rasters[raster_index], grid, clip);
            raster_index += 1;
        }
        push_copied_solid(out, solid, clip);
    }
    while raster_index < rasters.len() && rasters[raster_index].solids_behind <= end.solids {
        if rasters[raster_index].solids_behind == end.solids {
            push_copied_raster(out, &rasters[raster_index], grid, clip);
        }
        raster_index += 1;
    }
}

fn push_copied_solid(out: &mut Vec<SolidSceneElement>, solid: &SolidSceneElement, clip: Rect) {
    if solid.rgba[3] == 0 {
        return;
    }
    let Some(rectangle) = scene_within(solid.rectangle, clip) else {
        return;
    };
    out.push(SolidSceneElement {
        rectangle,
        rgba: solid.rgba,
        pointer_opaque: false,
    });
}

fn push_copied_raster(
    out: &mut Vec<SolidSceneElement>,
    raster: &PendingRasterSceneElement,
    grid: OutputGrid,
    clip: Rect,
) {
    if scene_within(raster.rectangle, clip).is_none() {
        return;
    }
    let width = i32::try_from(raster.image.width).unwrap_or(0);
    let height = i32::try_from(raster.image.height).unwrap_or(0);
    if width <= 0 || height <= 0 {
        return;
    }
    let origin_x = i64::from(grid.output.x) * i64::from(SCENE_UNITS_PER_PIXEL);
    let origin_y = i64::from(grid.output.y) * i64::from(SCENE_UNITS_PER_PIXEL);
    let rx = i32::try_from(scene_device_pixel(
        i64::from(raster.rectangle.x) - origin_x,
        grid.scale_percent,
    ))
    .unwrap_or(0);
    let ry = i32::try_from(scene_device_pixel(
        i64::from(raster.rectangle.y) - origin_y,
        grid.scale_percent,
    ))
    .unwrap_or(0);
    let pixels = raster.image.pixels.as_chunks::<4>().0;
    let runs = color_runs(0, 0, width, height, |x, y| {
        pixels[y as usize * width as usize + x as usize]
    });
    for run in runs {
        if run.sample[3] == 0 {
            continue;
        }
        let rect = grid.device_rect(rx + run.x, ry + run.y, run.width, run.height);
        if let Some(rectangle) = scene_within(rect, clip) {
            out.push(SolidSceneElement {
                rectangle,
                rgba: run.sample,
                pointer_opaque: false,
            });
        }
    }
}

/// The agents' pointers, each cut to its window's own surfaces, to what the
/// windows above leave of them, and to the displays: the broker refuses a
/// desktop whose pointer art stands partly on none of them, or across two.
fn remote_window_cursors(state: &DesktopState) -> Vec<SolidSceneElement> {
    let mut elements = Vec::new();
    if generation_state(state).locked() || generation_state(state).authentication.is_some() {
        return elements;
    }
    for input in &state.remote_input {
        if input.paused {
            continue;
        }
        let Some(pointer) = input.pointer else {
            continue;
        };
        let Some((index, window)) = state.windows.iter().enumerate().find(|(_, window)| {
            window.id == input.window && window.mapped && window.presentation.shown
        }) else {
            continue;
        };
        let content = window.presentation.frame.inset(window.rectangle);
        let x = content.x.saturating_add(pointer.x.round() as i32);
        let y = content.y.saturating_add(pointer.y.round() as i32);
        let from = elements.len();
        for row in 0..17 {
            push_solid(
                &mut elements,
                Rect {
                    x,
                    y: y.saturating_add(row),
                    width: 1 + row / 2,
                    height: 1,
                },
                remote_input_rgba(input),
                false,
            );
        }
        let visible = input
            .regions
            .iter()
            .flat_map(|region| title_bar_spans(state, index, *region))
            .collect::<Vec<_>>();
        let visible = distinct_outputs(state)
            .flat_map(|(_, output)| spans_on(output, &visible))
            .collect::<Vec<_>>();
        clip_elements_from(&mut elements, from, &visible);
    }
    elements.reverse();
    elements
}

/// Draws one window's title bar on one output's grid, clipped to `visible`.
pub(super) fn push_window_title_bar(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    state: &DesktopState,
    window: &DesktopWindow,
    (bar, visible): (Rect, &[Rect]),
    lit: Option<TitleControl>,
    detail: SceneDetail,
) -> Option<Rect> {
    let trace = title_trace(state, window);
    let tabs = tab_rects(state, window);
    let badge = window_badge(state, window);
    let spare = push_title_bar_face(
        elements,
        grid,
        bar,
        visible,
        TitleBarFace {
            // A grouped window's strip names every tab instead.
            title: if tabs.is_empty() { &window.title } else { "" },
            badge: badge
                .as_ref()
                .map_or(0, |badge| badge.rectangle.width + title_bar_padding()),
            focused: state.focused_window == Some(window.id),
            maximized: window.presentation.maximized,
            controls: window.decoration == WindowDecoration::Server,
            live: Some(TitleBarLive {
                code: window.id as u32,
                trace: &trace,
                sweep: title_sweep(window.id),
            }),
        },
        lit,
        detail,
    );
    if !tabs.is_empty() {
        push_tabs(elements, grid, state, window, &tabs, visible, detail);
    }
    if let Some(badge) = badge {
        push_window_badge(elements, grid, state, window, &badge, visible, detail);
        return None;
    }
    spare.filter(|_| tabs.is_empty())
}

fn push_window_badge(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    state: &DesktopState,
    window: &DesktopWindow,
    badge: &WindowBadge,
    visible: &[Rect],
    detail: SceneDetail,
) {
    let tint = shell_rgba(|palette| palette.remote_control_tint(badge.tint));
    let theme = shell_theme();
    let hovered = badge.rectangle.contains(state.pointer);
    skin::card(
        &mut ScenePainter::solids(elements, grid)
            .claiming(Claim::Everything)
            .clipped_to(visible),
        &theme,
        area(badge.rectangle),
        &outline_look(tint).corners(shell_corners(Rounding::Small)),
        skin::State::REST.hovered(hovered),
    );
    skin::card(
        &mut ScenePainter::solids(elements, grid)
            .claiming(Claim::Everything)
            .clipped_to(visible),
        &theme,
        area(badge.dot),
        &shell_look()
            .rest(ink(tint))
            .corners(shell_corners(Rounding::Small)),
        skin::State::REST,
    );
    if !detail.draws_entry_names() {
        return;
    }
    let font = body_font();
    let ink = if state.focused_window == Some(window.id) {
        text_rgba()
    } else {
        shell_rgba(|p| p.title_text_idle)
    };
    push_text(
        elements,
        grid,
        font,
        &badge.text,
        badge.dot.right() + title_bar_padding(),
        badge.rectangle.y + (badge.rectangle.height - font.line_height) / 2,
        ink,
    );
}

fn push_tabs(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    state: &DesktopState,
    window: &DesktopWindow,
    tabs: &[(u64, Rect)],
    visible: &[Rect],
    detail: SceneDetail,
) {
    let theme = shell_theme();
    let look = desktop_button_look();
    let focused = state.focused_window == Some(window.id);
    let ink = if focused {
        text_rgba()
    } else {
        shell_rgba(|p| p.title_text_idle)
    };
    for (member, rectangle) in tabs {
        skin::bar_button(
            &mut ScenePainter::solids(elements, grid)
                .claiming(Claim::Everything)
                .clipped_to(visible),
            &theme,
            area(*rectangle),
            &look,
            skin::State::REST
                .selected(*member == window.id)
                .hovered(rectangle.contains(state.pointer)),
        );
        if !detail.draws_entry_names() {
            continue;
        }
        let font = body_font();
        let padding = title_bar_padding();
        let text = fitted_text(
            font,
            &tab_title(state, *member),
            (rectangle.width - padding * 2).max(0),
        );
        if !text.is_empty() {
            push_text(
                elements,
                grid,
                font,
                &text,
                rectangle.x + padding,
                rectangle.y + (rectangle.height - font.line_height) / 2,
                ink,
            );
        }
    }
}

/// What a theme's title bar may show of a window beyond its name
/// (`title_bar_live`): its code, the trace of the screen it stands on, and
/// a pass of light crossing its bar.
#[derive(Clone, Copy, Debug)]
pub(super) struct TitleBarLive<'a> {
    pub(super) code: u32,
    pub(super) trace: &'a [u8],
    pub(super) sweep: Option<f32>,
}

/// Title-bar content shared between mapped windows and launch placeholders
/// (which lack controls and live state because no window exists behind them yet).
#[derive(Clone, Copy, Debug)]
pub(super) struct TitleBarFace<'a> {
    pub(super) title: &'a str,
    pub(super) focused: bool,
    pub(super) maximized: bool,
    pub(super) controls: bool,
    /// How much of the right end of the name's strip the chat badge of a
    /// chat-controlled window takes ([`window_badge`]).
    pub(super) badge: i32,
    pub(super) live: Option<TitleBarLive<'a>>,
}

pub(super) fn push_title_bar_face(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    bar: Rect,
    visible: &[Rect],
    face: TitleBarFace<'_>,
    lit: Option<TitleControl>,
    detail: SceneDetail,
) -> Option<Rect> {
    let focused = face.focused;
    let ink = if focused {
        text_rgba()
    } else {
        shell_rgba(|p| p.title_text_idle)
    };
    let controls = if face.controls {
        title_controls(bar)
    } else {
        Vec::new()
    };
    // Always draw every control's box even when unhovered so element list length stays
    // constant on pointer motion and lighting a control only repaints that box.
    let buttons = controls
        .iter()
        .map(|(control, box_rectangle)| skin::TitleControl {
            area: area(*box_rectangle),
            icon: match control.mark(face.maximized) {
                TitleMark::Minimize => skin::Icon::Minimize,
                TitleMark::Maximize => skin::Icon::Maximize,
                TitleMark::Restore => skin::Icon::Restore,
                TitleMark::Close => skin::Icon::Close,
            },
            look: title_button_look(*control == TitleControl::Close, ink),
            state: skin::State::REST.hovered(lit == Some(*control)),
        })
        .collect::<Vec<_>>();
    // Claim::Everything on the title strip keeps windows underneath from stealing
    // clicks meant for the foreground window's chrome.
    let theme = shell_theme();
    let look = title_bar_look();
    skin::title_bar_live(
        &mut ScenePainter::solids(elements, grid)
            .claiming(Claim::Everything)
            .clipped_to(visible),
        &theme,
        area(bar),
        &look,
        &buttons,
        detail.draws_controls(),
        &skin::TitleLive {
            focused,
            ink: Some(seeddesk_ui::appearance::theme::Color::from_premultiplied(
                ink,
            )),
            light: Some(seeddesk_ui::appearance::theme::Color::from_premultiplied(
                focus_border_rgba(),
            )),
            code: face.live.map(|live| live.code),
            activity: face.live.map_or(&[], |live| live.trace),
            scan: face.live.and_then(|live| live.sweep),
        },
    );
    // A variant keeping room of its own beside the buttons keeps it from the
    // name too.
    let kept = if face.controls {
        skin::title_art_width(&theme, &look, bar.width)
    } else {
        0
    };
    // Gated on draws_entry_names() rather than control marks because client titles are
    // the largest per-window text and a bar's position still identifies its window without them.
    if detail.draws_entry_names() && !face.title.is_empty() {
        if let Some(label) = title_bar_label(bar, &controls)
            .map(|label| Rect {
                width: label.width - kept - face.badge,
                ..label
            })
            .filter(|label| label.width > 0)
        {
            let font = heading_font();
            let text = fitted_text(font, face.title, label.width);
            if !text.is_empty() {
                let from = elements.len();
                let line = shell_line(font, &text);
                push_text_line(
                    elements,
                    grid,
                    font,
                    &line,
                    (&text, None),
                    (label.x, label.y + (label.height - font.line_height) / 2),
                    ink,
                );
                if !controls.is_empty() && kinegram::accepts(&theme, detail) {
                    return kinegram::spare(
                        bar,
                        label,
                        line.width.ceil() as i32,
                        &elements[from..],
                    );
                }
            }
        }
    }
    None
}

pub(super) fn push_title_mark(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    box_rectangle: Rect,
    mark: TitleMark,
    rgba: [u8; 4],
) {
    let center_x = grid.device_x(box_rectangle.x + box_rectangle.width / 2);
    let center_y = grid.device_y(box_rectangle.y + box_rectangle.height / 2);
    for run in title_mark_runs(mark, grid.scale_percent).iter() {
        push_device_run(
            elements,
            grid,
            center_x + run.x,
            center_y + run.y,
            run.width,
            run.height,
            premultiplied_rgba(rgba, run.sample),
        );
    }
}

/// Clips elements since from (and their associated skin placements via cut_solids_from) to visible
/// rects.
pub(super) fn clip_elements_from(
    elements: &mut Vec<SolidSceneElement>,
    from: usize,
    visible: &[Rect],
) {
    let visible = visible
        .iter()
        .copied()
        .map(SceneRect::from_logical)
        .collect::<Vec<_>>();
    cut_solids_from(elements, from, &visible);
}

/// Four non-overlapping focus-ring bands (above, below, left, right) matching skin::focus_bands;
/// horizontal bands span the full width so corners are never drawn twice.
#[cfg(test)]
pub(super) fn focus_border_bands(rectangle: Rect) -> [Rect; 4] {
    skin::focus_bands(area(rectangle), focus_border_width()).map(|band| Rect {
        x: band.x,
        y: band.y,
        width: band.width,
        height: band.height,
    })
}

/// True if maximized, fullscreen, or matching an output's full rect (e.g. a hand-sized
/// window when the bar is hidden), leaving no outside room for a focus border.
pub(super) fn window_fills_its_screen(state: &DesktopState, window: &DesktopWindow) -> bool {
    window.presentation.maximized
        || window.presentation.fullscreen
        || state
            .outputs
            .iter()
            .any(|output| rectangle_fits(*output, window.rectangle))
}

/// Draws a near-invisible pointer-opaque claim square (keeping border clicks off the client
/// surface)
/// and resize arrow, clipped to outputs so screen edges never invalidate the scene.
pub(super) fn push_resize_affordance(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    pointer: Point,
    edges: ResizeEdges,
    outputs: &[Rect],
) {
    let claim = Rect {
        x: pointer.x.floor() as i32 - 1,
        y: pointer.y.floor() as i32 - 1,
        width: 3,
        height: 3,
    };
    push_pointer_claim(
        ScenePainter::solids(elements, grid).clipped_to(outputs),
        claim,
    );
    // Sampled and clipped on the hotspot's display grid alone:
    // the small arrow never spans a display seam.
    let center_x = grid.device_x(pointer.x.round() as i32);
    let center_y = grid.device_y(pointer.y.round() as i32);
    for run in resize_icon_runs(edges, grid.scale_percent).iter() {
        push_device_run(
            elements,
            grid,
            center_x + run.x,
            center_y + run.y,
            run.width,
            run.height,
            premultiplied_rgba(resize_icon_rgba(), run.sample),
        );
    }
}

pub(super) const ARROW_HALF_LENGTH: f32 = 10.5;
pub(super) const ARROW_HEAD_LENGTH: f32 = 6.0;
pub(super) const ARROW_HEAD_HALF_WIDTH: f32 = 5.5;
pub(super) const ARROW_SHAFT_HALF_THICKNESS: f32 = 1.5;

/// Hotspot-centered resize arrow coverage runs; corner arrows rotate the same
/// continuous silhouette by 45 degrees so all directions share one sampler.
pub(super) fn resize_icon_runs(edges: ResizeEdges, scale_percent: u32) -> Rc<Vec<CoverageRun>> {
    shell_art(ShellArt::ResizeIcon(edges), scale_percent, || {
        match (edges.horizontal, edges.vertical) {
            (None, None) => Vec::new(),
            (Some(_), None) => icon_runs(10, 5, scale_percent, axis_arrow_covers),
            (None, Some(_)) => icon_runs(5, 10, scale_percent, |x, y| axis_arrow_covers(y, x)),
            (Some(horizontal), Some(vertical)) => {
                // Top-left and bottom-right corners share the falling diagonal;
                // the other two corners share the rising one.
                let falling = matches!(
                    (horizontal, vertical),
                    (HorizontalResizeEdge::Left, VerticalResizeEdge::Top)
                        | (HorizontalResizeEdge::Right, VerticalResizeEdge::Bottom)
                );
                // The turned arrow reaches 10.5 pixels along its diagonal,
                // which is 7.42 pixels on each axis, so the same box still
                // holds it.
                icon_runs(7, 7, scale_percent, move |x, y| {
                    let along = if falling { x + y } else { x - y };
                    let across = if falling { x - y } else { x + y };
                    axis_arrow_covers(along * FRAC_1_SQRT_2, across * FRAC_1_SQRT_2)
                })
            }
        }
    })
}

/// Cache key for static-silhouette shell art: avoids re-rasterizing cursor and shell
/// icons on every pointer-motion scene refresh across the small set of active display scales.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum ShellArt {
    /// Menu button sprout at one of FLOAT_SUBPIXELS drift sub-positions; width/height are in the
    /// key
    /// so runtime text-size or shell-spacing changes never hit stale cached runs.
    Sprout {
        subpixel: i32,
        width: i32,
        height: i32,
    },
    /// The same mark at the window switcher's larger icon size. The panel it
    /// stands in never drifts, so this one is only ever sampled on the pixel
    /// grid.
    SwitcherSprout {
        width: i32,
        height: i32,
    },
    MenuIcon(MenuIcon),
    WindowIcon {
        icon: WindowIcon,
        half_width: i32,
        half_height: i32,
    },
    ResizeIcon(ResizeEdges),
    TitleMark(TitleMark),
    /// The conditional warning badge's rounded triangle. It is sampled on
    /// each display's device grid rather than built from logical scanlines,
    /// so its diagonal edges stay smooth at every render scale.
    WarningBadge,
    /// Status mark at half-extent half; included in the cache key alongside render scale
    /// because the bar and volume overlay draw it at different sizes.
    StatusMark {
        mark: StatusMark,
        half: i32,
    },
    /// One of the marks designed as whole logical rectangles, sampled from
    /// the icon set under a style that does not draw it as designed.
    Patch(PatchMark),
    /// A box a mark stands on or in — a count's plate, the frame standing in
    /// for a picture — `width` by `height`, its wall `wall` deep or solid
    /// when that is nothing, sampled under a style that turns its corners.
    MarkBox {
        width: i32,
        height: i32,
        wall: i32,
    },
}

pub(super) type ShellArtCache = HashMap<(ShellArt, u32, IconStyle), Rc<Vec<CoverageRun>>>;

/// Cached sampled cursors keyed by (cursor, scale_percent, shake_growth, chosen_size,
/// pointer_look).
pub(super) type CursorArtCache =
    HashMap<(PointerCursor, u32, u32, u32, PointerLook), Rc<Vec<CursorSpan>>>;

/// Cap for CURSOR_ART (256 entries) before clearing the whole cache; prevents unbounded
/// growth from large shake-grown cursors at high scales (up to 400%) without LRU overhead.
pub(super) const MAX_CURSOR_ART: usize = 256;

thread_local! {
    pub(super) static SHELL_ART: RefCell<ShellArtCache> = RefCell::new(HashMap::new());
    /// The pointer is the one piece of shell art drawn in two colors, and the
    /// only one the broker takes as cursor spans rather than as scene
    /// elements, so its finished spans are kept on their own.
    pub(super) static CURSOR_ART: RefCell<CursorArtCache> = RefCell::new(HashMap::new());
}

pub(super) fn shell_art(
    art: ShellArt,
    scale_percent: u32,
    sample: impl FnOnce() -> Vec<CoverageRun>,
) -> Rc<Vec<CoverageRun>> {
    let key = (art, scale_percent, IconStyle::current());
    if let Some(runs) = SHELL_ART.with(|cache| cache.borrow().get(&key).cloned()) {
        return runs;
    }
    let runs = Rc::new(sample());
    SHELL_ART.with(|cache| cache.borrow_mut().insert(key, Rc::clone(&runs)));
    runs
}

/// Cursor ink primitive around the hotspot: non-cut shapes union into the fill, borders within
/// pointer outline are stroked, and cut shapes subtract from fill so their inner stroke shows
/// through.
#[derive(Clone, Debug)]
pub(super) struct CursorInk {
    pub(super) shape: InkShape,
    pub(super) cut: bool,
}

/// Reuses icon_set::ink::Shape since cursor sampling only queries covers and border_distance.
pub(super) use seeddesk_ui::appearance::icon_set::ink::Shape as InkShape;

impl CursorInk {
    pub(super) fn polygon(points: &[(f32, f32)]) -> Self {
        Self {
            shape: InkShape::Polygon(points.to_vec()),
            cut: false,
        }
    }

    pub(super) fn stroke(points: &[(f32, f32)], half_width: f32) -> Self {
        Self {
            shape: InkShape::Stroke {
                points: points.to_vec(),
                half_width,
                closed: false,
            },
            cut: false,
        }
    }

    pub(super) fn closed_stroke(points: &[(f32, f32)], half_width: f32) -> Self {
        Self {
            shape: InkShape::Stroke {
                points: points.to_vec(),
                half_width,
                closed: true,
            },
            cut: false,
        }
    }

    pub(super) fn disc(center: (f32, f32), radius: f32) -> Self {
        Self {
            shape: InkShape::Disc { center, radius },
            cut: false,
        }
    }

    pub(super) fn ring(center: (f32, f32), radius: f32, half_width: f32) -> Self {
        Self {
            shape: InkShape::Ring {
                center,
                radius,
                half_width,
            },
            cut: false,
        }
    }

    pub(super) fn cut(self) -> Self {
        Self { cut: true, ..self }
    }

    /// Scales and rotates by turn radians around the local origin, then translates the origin to
    /// offset.
    pub(super) fn placed(&self, scale: f32, turn: f32, offset: (f32, f32)) -> Self {
        Self {
            shape: self.shape.placed(scale, turn, offset),
            cut: self.cut,
        }
    }

    pub(super) fn covers(&self, x: f32, y: f32) -> bool {
        self.shape.covers(x, y)
    }

    /// Unsigned distance from (x, y) to the shape's border (inside or outside),
    /// keeping cursor strokes uniformly thick on both sides of the ink.
    pub(super) fn border_distance(&self, x: f32, y: f32) -> f32 {
        self.shape.border_distance(x, y)
    }

    pub(super) fn bounds(&self) -> (f32, f32, f32, f32) {
        self.shape.bounds()
    }
}

pub(super) use seeddesk_ui::appearance::icon_set::ink::segment_distance;

/// Precomputes per-piece bounding boxes (reach) for AABB culling: cursors are sampled 16x per
/// pixel,
/// so skipping out-of-reach strokes keeps multi-stroke cursors as fast as a single polygon.
pub(super) struct CursorFigure {
    pub(super) ink: Vec<(CursorInk, (f32, f32, f32, f32))>,
    pub(super) colours: PointerColours,
    pub(super) outline: f32,
}

impl CursorFigure {
    #[cfg(test)]
    pub(super) fn new(ink: Vec<CursorInk>) -> Self {
        Self::in_look(ink, PointerLook::current())
    }

    /// The figure `ink` describes in `look`, with every piece's reach grown by
    /// the stroke, because a piece's stroke is drawn wherever its border
    /// reaches rather than only where the piece itself does.
    pub(super) fn in_look(ink: Vec<CursorInk>, look: PointerLook) -> Self {
        let outline = look.outline();
        let ink = ink
            .into_iter()
            .map(|piece| {
                let (left, top, right, bottom) = piece.bounds();
                (
                    piece,
                    (
                        left - outline,
                        top - outline,
                        right + outline,
                        bottom + outline,
                    ),
                )
            })
            .collect();
        Self {
            ink,
            colours: look.colours,
            outline,
        }
    }

    /// Cursor bounding box in cursor pixels: always includes hotspot (0, 0) regardless of offset,
    /// and excludes cut pieces (which only subtract from pieces they lie inside).
    pub(super) fn reach(&self) -> (f32, f32, f32, f32) {
        self.ink.iter().filter(|(piece, _)| !piece.cut).fold(
            (0.0f32, 0.0f32, 0.0f32, 0.0f32),
            |(left, top, right, bottom), (_, reach)| {
                (
                    left.min(reach.0),
                    top.min(reach.1),
                    right.max(reach.2),
                    bottom.max(reach.3),
                )
            },
        )
    }

    /// Returns (filled, stroked) at (x, y). Skips expensive border-distance checks
    /// whenever filled is true because filled samples are always stroked.
    pub(super) fn sample(&self, x: f32, y: f32) -> (bool, bool) {
        let (mut filled, mut cut) = (false, false);
        for (piece, reach) in &self.ink {
            if x < reach.0 || y < reach.1 || x > reach.2 || y > reach.3 {
                continue;
            }
            if piece.covers(x, y) {
                if piece.cut {
                    cut = true;
                } else {
                    filled = true;
                }
            }
        }
        if filled && !cut {
            return (true, true);
        }
        let stroked = self.ink.iter().any(|(piece, reach)| {
            x >= reach.0
                && y >= reach.1
                && x <= reach.2
                && y <= reach.3
                && piece.border_distance(x, y) <= self.outline
        });
        (false, stroked)
    }

    /// Resolves fill and outline into one premultiplied pixel (sampled device px per cursor px):
    /// emitting two overlapping spans would blend each with the window behind and leak a seam along
    /// the inner edge.
    pub(super) fn pixel(&self, x: i32, y: i32, sampled: f32) -> [u8; 4] {
        let step = 1.0 / COVERAGE_SAMPLES as f32;
        let (mut fill, mut stroked) = (0u32, 0u32);
        for row in 0..COVERAGE_SAMPLES {
            for column in 0..COVERAGE_SAMPLES {
                let sample_x = (column as f32 + 0.5).mul_add(step, x as f32) / sampled;
                let sample_y = (row as f32 + 0.5).mul_add(step, y as f32) / sampled;
                let (filled, near) = self.sample(sample_x, sample_y);
                fill += u32::from(filled);
                stroked += u32::from(near);
            }
        }
        let samples = (COVERAGE_SAMPLES * COVERAGE_SAMPLES) as u32;
        let coverage =
            |hits: u32| u8::try_from(hits * 255 / samples).expect("coverage alpha fits u8");
        cursor_colour(coverage(fill), coverage(stroked), self.colours)
    }
}

/// The pointer's fill and outline, premultiplied.
pub(super) type PointerColours = [[u8; 4]; 2];

pub(super) fn pointer_colours() -> PointerColours {
    [cursor_fill_rgba(), cursor_outline_rgba()]
}

pub(super) fn cursor_colour(fill: u8, stroked: u8, colours: PointerColours) -> [u8; 4] {
    // The stroked silhouette holds the fill, so every sample the fill claimed
    // is one the stroke claimed too and the outline keeps what is left.
    let outline = stroked
        .checked_sub(fill)
        .expect("the stroked silhouette covers everything the fill does");
    let [fill_rgba, outline_rgba] = colours;
    let channel = |index: usize| {
        let ink = u32::from(fill_rgba[index]) * u32::from(fill)
            + u32::from(outline_rgba[index]) * u32::from(outline);
        u8::try_from((ink + 127) / 255).expect("a blended cursor channel fits u8")
    };
    [channel(0), channel(1), channel(2), stroked]
}

/// A drawing in the pointer's own hand, sampled `sampled` device pixels to one
/// of its own, as device-pixel runs around its origin in premultiplied colour.
pub(super) fn ink_runs(ink: Vec<CursorInk>, sampled: f32) -> Vec<ColorRun> {
    ink_runs_in(ink, sampled, PointerLook::current())
}

pub(super) fn ink_runs_in(ink: Vec<CursorInk>, sampled: f32, look: PointerLook) -> Vec<ColorRun> {
    let figure = CursorFigure::in_look(ink, look);
    let (left, top, right, bottom) = figure.reach();
    let device = |pixels: f32| pixels * sampled;
    color_runs(
        device(left).floor() as i32,
        device(top).floor() as i32,
        device(right).ceil() as i32,
        device(bottom).ceil() as i32,
        |x, y| figure.pixel(x, y, sampled),
    )
}

pub(super) fn cursor_spans_of(runs: &[ColorRun], scale_percent: u32) -> Vec<CursorSpan> {
    let units = |device: i32| device_pixel_scene_units(device, scale_percent);
    runs.iter()
        .map(|run| CursorSpan {
            dx: units(run.x),
            dy: units(run.y),
            width: units(run.x + run.width) - units(run.x),
            height: units(run.y + run.height) - units(run.y),
            rgba: run.sample,
        })
        .collect()
}

/// Cached cursor spans at scale_percent and shake growth with hotspot at top-left of device pixel
/// (0, 0);
/// spans may start at negative coordinates due to stroke overhang.
pub(super) fn cursor_art(
    cursor: PointerCursor,
    scale_percent: u32,
    growth: u32,
) -> Rc<Vec<CursorSpan>> {
    let chosen = seeddesk_ui::appearance::cursor_size().percent();
    let key = (
        cursor,
        scale_percent,
        growth.min(CURSOR_SIZE_STEPS),
        chosen,
        PointerLook::current(),
    );
    if let Some(spans) = CURSOR_ART.with(|cache| cache.borrow().get(&key).cloned()) {
        return spans;
    }
    let sampled = cursor_sampling(scale_percent, key.2);
    let spans = Rc::new(cursor_spans_of(
        &ink_runs_in(cursor_ink_in(cursor, key.4.shapes), sampled, key.4),
        scale_percent,
    ));
    CURSOR_ART.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= MAX_CURSOR_ART {
            cache.clear();
        }
        cache.insert(key, Rc::clone(&spans));
    });
    spans
}

/// Device pixels per cursor pixel: multiplies scale_percent, shake growth, and user cursor size
/// before sampling so stroke width and rounded ends scale proportionally instead of thinning.
pub(super) fn cursor_sampling(scale_percent: u32, growth: u32) -> f32 {
    let chosen = seeddesk_ui::appearance::cursor_size().percent();
    scale_percent as f32 / 100.0 * cursor_size(growth.min(CURSOR_SIZE_STEPS)) * chosen as f32
        / 100.0
}

/// Menu sprout shifted down by subpixel/8 device px via half-coverage interpolation of the source
/// bitmap (avoiding blur at non-1x scales); samples 1 extra bottom row for subpixel overhang.
pub(super) fn sprout_art(scale_percent: u32, subpixel: i32) -> Rc<Vec<CoverageRun>> {
    let (width, height) = (seed_icon_width(), seed_icon_height());
    let art = ShellArt::Sprout {
        subpixel,
        width,
        height,
    };
    shell_art(art, scale_percent, || {
        let scale = scale_percent as f32 / 100.0;
        let offset = subpixel as f32 / FLOAT_SUBPIXELS as f32;
        coverage_runs(
            0,
            0,
            (width as f32 * scale).ceil() as i32,
            (height as f32 * scale).ceil() as i32 + 1,
            |x, y| bitmap_covers(SEED_ICON_ROWS, x / scale, (y - offset) / scale),
        )
    })
}

/// Enlarged switcher sprout resampled from the stored coverage field so scaling stays crisp instead
/// of pixelated.
pub(super) fn switcher_sprout_art(scale_percent: u32) -> Rc<Vec<CoverageRun>> {
    let (width, height) = (switcher_icon_width(), switcher_icon_height());
    shell_art(
        ShellArt::SwitcherSprout { width, height },
        scale_percent,
        || bitmap_runs(SEED_ICON_ROWS, width, height, scale_percent),
    )
}

pub(super) fn bitmap_runs(
    rows: &[&str],
    width: i32,
    height: i32,
    scale_percent: u32,
) -> Vec<CoverageRun> {
    let scale = scale_percent as f32 / 100.0;
    let across = width as f32 * scale / rows.first().map_or(1.0, |row| row.len() as f32);
    let down = height as f32 * scale / rows.len() as f32;
    coverage_runs(
        0,
        0,
        (width as f32 * scale).ceil() as i32,
        (height as f32 * scale).ceil() as i32,
        |x, y| bitmap_covers(rows, x / across, y / down),
    )
}

/// Draws the Menu sprout shifted by lift logical px: splits device-pixel lift into integer
/// pixel offset and FLOAT_SUBPIXELS subpixel index (rest = 0, matching static bar placement).
pub(super) fn push_sprout(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    icon: Rect,
    lift: f32,
) {
    let left = grid.device_x(icon.x);
    let top = grid.device_y(icon.y);
    let steps = (-lift * grid.scale() * FLOAT_SUBPIXELS as f32).round() as i32;
    let (whole, subpixel) = (
        steps.div_euclid(FLOAT_SUBPIXELS),
        steps.rem_euclid(FLOAT_SUBPIXELS),
    );
    for run in sprout_art(grid.scale_percent, subpixel).iter() {
        push_device_run(
            elements,
            grid,
            left + run.x,
            top + whole + run.y,
            run.width,
            run.height,
            premultiplied_rgba(seed_rgba(), run.sample),
        );
    }
}

pub(super) fn push_coverage_runs(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    runs: &[CoverageRun],
    icon: Rect,
    rgba: [u8; 4],
) {
    let left = grid.device_x(icon.x);
    let top = grid.device_y(icon.y);
    for run in runs {
        push_device_run(
            elements,
            grid,
            left + run.x,
            top + run.y,
            run.width,
            run.height,
            premultiplied_rgba(rgba, run.sample),
        );
    }
}

/// Interpolates bitmap coverage between pixel centers with a 0.5 threshold to reconstruct
/// a resolution-independent continuous silhouette.
pub(super) fn bitmap_covers(rows: &[&str], x: f32, y: f32) -> bool {
    let sample = |column: i32, row: i32| -> f32 {
        let Ok(row) = usize::try_from(row) else {
            return 0.0;
        };
        let Ok(column) = usize::try_from(column) else {
            return 0.0;
        };
        rows.get(row)
            .and_then(|row| row.as_bytes().get(column))
            .map_or(0.0, |byte| f32::from(coverage_nibble(*byte)) / 15.0)
    };
    let left = (x - 0.5).floor();
    let top = (y - 0.5).floor();
    let fraction_x = x - 0.5 - left;
    let fraction_y = y - 0.5 - top;
    let (left, top) = (left as i32, top as i32);
    let upper = sample(left, top) * (1.0 - fraction_x) + sample(left + 1, top) * fraction_x;
    let lower = sample(left, top + 1) * (1.0 - fraction_x) + sample(left + 1, top + 1) * fraction_x;
    upper * (1.0 - fraction_y) + lower * fraction_y >= 0.5
}

pub(super) fn axis_arrow_covers(x: f32, y: f32) -> bool {
    let along = x.abs();
    if along > ARROW_HALF_LENGTH {
        return false;
    }
    if along <= ARROW_HALF_LENGTH - ARROW_HEAD_LENGTH {
        return y.abs() <= ARROW_SHAFT_HALF_THICKNESS;
    }
    y.abs() <= ARROW_HEAD_HALF_WIDTH * (ARROW_HALF_LENGTH - along) / ARROW_HEAD_LENGTH
}

/// Rasterizes a logical [-half_width, half_width] x [-half_height, half_height] icon at
/// scale_percent;
/// predicate takes logical coords with hotspot at the center of device pixel (0, 0).
pub(super) fn icon_runs(
    half_width: i32,
    half_height: i32,
    scale_percent: u32,
    covers: impl Fn(f32, f32) -> bool,
) -> Vec<CoverageRun> {
    let scale = scale_percent as f32 / 100.0;
    let extent = |half: i32| ((half as f32 + 0.5) * scale).ceil() as i32;
    let (half_width, half_height) = (extent(half_width), extent(half_height));
    coverage_runs(
        -half_width,
        -half_height,
        half_width + 1,
        half_height + 1,
        |x, y| covers((x - 0.5) / scale, (y - 0.5) / scale),
    )
}

/// Uniform-sample rectangle shared by single-color coverage rasterization (u8) and multi-color
/// pixel rasterization ([u8; 4]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Run<Sample> {
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) width: i32,
    pub(super) height: i32,
    pub(super) sample: Sample,
}

pub(super) type CoverageRun = Run<u8>;
/// A drawing whose color varies across it: the sample is a pixel's own
/// premultiplied color.
pub(super) type ColorRun = Run<[u8; 4]>;

/// Samples per axis inside one pixel. Sixteen samples give seventeen coverage
/// levels: fine enough that a sloped edge reads as smooth, coarse enough that
/// neighbouring pixels along it still share a level and merge into one run.
pub(super) use seeddesk_shell_paint::raster::COVERAGE_SAMPLES;

/// Rasterizes [left, right) x [top, bottom) into maximal uniform-coverage runs;
/// pixel (x, y) spans [x, x + 1) x [y, y + 1).
pub(super) fn coverage_runs(
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    covers: impl Fn(f32, f32) -> bool,
) -> Vec<CoverageRun> {
    sampled_runs(left, top, right, bottom, 0, |x, y| {
        pixel_coverage(x, y, &covers)
    })
}

/// Rasterizes a drawing that colors its own pixels over the same box, into
/// maximal uniform-color rectangles. A pixel the drawing leaves fully
/// transparent produces nothing.
pub(super) fn color_runs(
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    color: impl Fn(i32, i32) -> [u8; 4],
) -> Vec<ColorRun> {
    sampled_runs(left, top, right, bottom, [0; 4], color)
}

/// Merges equal-sample horizontal runs vertically across consecutive rows to minimize element count
/// on straight edges/shafts; skips pixels matching empty.
pub(super) fn sampled_runs<Sample: Copy + PartialEq>(
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    empty: Sample,
    sample: impl Fn(i32, i32) -> Sample,
) -> Vec<Run<Sample>> {
    let mut finished = Vec::new();
    let mut open: Vec<Run<Sample>> = Vec::new();
    for y in top..bottom {
        let mut row: Vec<Run<Sample>> = Vec::new();
        let mut current = empty;
        let mut start = left;
        // An empty sentinel column past the right edge flushes the last run.
        for x in left..=right {
            let sampled = if x == right { empty } else { sample(x, y) };
            if sampled == current {
                continue;
            }
            if current != empty {
                row.push(Run {
                    x: start,
                    y,
                    width: x - start,
                    height: 1,
                    sample: current,
                });
            }
            current = sampled;
            start = x;
        }
        for run in &mut row {
            if let Some(index) = open.iter().position(|above| {
                above.x == run.x && above.width == run.width && above.sample == run.sample
            }) {
                let above = open.swap_remove(index);
                *run = Run {
                    height: above.height + 1,
                    ..above
                };
            }
        }
        finished.append(&mut open);
        open = row;
    }
    finished.append(&mut open);
    finished
}

pub(super) fn pixel_coverage(x: i32, y: i32, covers: &impl Fn(f32, f32) -> bool) -> u8 {
    let step = 1.0 / COVERAGE_SAMPLES as f32;
    let mut hits = 0u32;
    for row in 0..COVERAGE_SAMPLES {
        for column in 0..COVERAGE_SAMPLES {
            let sample_x = (column as f32 + 0.5).mul_add(step, x as f32);
            let sample_y = (row as f32 + 0.5).mul_add(step, y as f32);
            hits += u32::from(covers(sample_x, sample_y));
        }
    }
    let samples = (COVERAGE_SAMPLES * COVERAGE_SAMPLES) as u32;
    u8::try_from(hits * 255 / samples).expect("coverage alpha fits u8")
}

pub(super) fn ink_figure(icon: Icon) -> IconFigure {
    match icon.design(&IconStyle::current()) {
        IconDesign::Ink { figure, .. } => figure,
        IconDesign::Sketch(_) => unreachable!("the shell writes its own marks in its own way"),
    }
}

pub(super) fn menu_icon_runs(icon: MenuIcon, scale_percent: u32) -> Rc<Vec<CoverageRun>> {
    shell_art(ShellArt::MenuIcon(icon), scale_percent, || {
        let figure = ink_figure(match icon {
            MenuIcon::Power => Icon::Power,
            MenuIcon::Search => Icon::Search,
        });
        icon_runs(
            MENU_ICON_HALF_EXTENT,
            MENU_ICON_HALF_EXTENT,
            scale_percent,
            |dx, dy| figure.covers(dx, dy),
        )
    })
}

pub(super) fn window_icon_runs(icon: WindowIcon, scale_percent: u32) -> Rc<Vec<CoverageRun>> {
    let s = shell_spacing();
    let (half_width, half_height) = (
        shell_px(s.window_icon_half_width),
        shell_px(s.window_icon_half_height),
    );
    let art = ShellArt::WindowIcon {
        icon,
        half_width,
        half_height,
    };
    shell_art(art, scale_percent, || {
        let figure = ink_figure(Icon::Program(match icon {
            WindowIcon::Terminal => ProgramMark::Terminal,
            WindowIcon::Mutator => ProgramMark::Mutator,
            WindowIcon::Plain => ProgramMark::Plain,
        }));
        icon_runs(half_width, half_height, scale_percent, |dx, dy| {
            figure.covers(dx, dy)
        })
    })
}

pub(super) fn title_mark_runs(mark: TitleMark, scale_percent: u32) -> Rc<Vec<CoverageRun>> {
    shell_art(ShellArt::TitleMark(mark), scale_percent, || {
        let figure = ink_figure(match mark {
            TitleMark::Minimize => Icon::Minimize,
            TitleMark::Maximize => Icon::Maximize,
            TitleMark::Restore => Icon::Restore,
            TitleMark::Close => Icon::Close,
        });
        icon_runs(
            TITLE_MARK_HALF_EXTENT,
            TITLE_MARK_HALF_EXTENT,
            scale_percent,
            |dx, dy| figure.covers(dx, dy),
        )
    })
}

pub(super) const WARNING_BADGE_HALF_WIDTH: i32 = 13;
pub(super) const WARNING_BADGE_HALF_HEIGHT: i32 = 11;

pub(super) fn warning_badge_runs(scale_percent: u32) -> Rc<Vec<CoverageRun>> {
    shell_art(ShellArt::WarningBadge, scale_percent, || {
        let figure = ink_figure(Icon::WarningBadge);
        icon_runs(
            WARNING_BADGE_HALF_WIDTH,
            WARNING_BADGE_HALF_HEIGHT,
            scale_percent,
            |dx, dy| figure.covers(dx, dy),
        )
    })
}

#[cfg(test)]
pub(super) use seeddesk_ui::appearance::icon_set::shell::{
    MUTATOR_ICON_END, MUTATOR_ICON_LINE, MUTATOR_ICON_PAIRED_RUNG, MUTATOR_ICON_RAIL,
    MUTATOR_ICON_SLIPPED_RUNG, PLAIN_ICON_TITLE_BOTTOM, WINDOW_ICON_FRAME,
    WINDOW_ICON_SCREEN_HALF_HEIGHT, WINDOW_ICON_SCREEN_HALF_WIDTH,
};

pub(super) use seeddesk_shell_paint::primitives::push_device_run;

pub(super) use seeddesk_shell_paint::primitives::push_clipped;
