//! Renderer-independent input, selection, viewport and frame models.
#![forbid(unsafe_code)]

pub mod clipboard;
// The clock hook the core installs its harness clock in.
pub use seeddesk_ui_contract::clock;
pub mod moved_controls;
pub mod shown_text;
pub mod stable_list;
pub mod wheel_scroll;
use seeddesk_text::text_layout;
pub use seeddesk_text::{
    text_field_command, TextDirection, TextFieldCommand, TextFieldEdit, TextFieldKey,
    TextFieldModifiers,
};
pub use stable_list::StableList;

/// How long an automatically changed interaction target remains inactive.
pub const TARGET_SETTLE: std::time::Duration = std::time::Duration::from_millis(500);

use std::{
    cell::Cell,
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};

/// Revision-keyed immutable UI projection shared across drawing, hit testing, scrolling,
/// inspection, and accessibility in one UI turn so consumers do not rebuild the tree independently.
pub struct RetainedViewport<K, V> {
    key: Option<K>,
    value: Option<Arc<V>>,
    builds: u64,
}

impl<K: fmt::Debug, V> fmt::Debug for RetainedViewport<K, V> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RetainedViewport")
            .field("key", &self.key)
            .field("retained", &self.value.is_some())
            .field("builds", &self.builds)
            .finish()
    }
}

impl<K, V> Default for RetainedViewport<K, V> {
    fn default() -> Self {
        Self {
            key: None,
            value: None,
            builds: 0,
        }
    }
}

impl<K: Eq, V> RetainedViewport<K, V> {
    pub fn snapshot(&mut self, key: K, build: impl FnOnce() -> V) -> Arc<V> {
        if self.key.as_ref() == Some(&key) {
            if let Some(value) = &self.value {
                return Arc::clone(value);
            }
        }
        let value = Arc::new(build());
        self.key = Some(key);
        self.value = Some(Arc::clone(&value));
        self.builds = self.builds.saturating_add(1);
        value
    }

    pub fn release(&mut self) {
        self.key = None;
        self.value = None;
    }

    pub fn retained(&self) -> Option<&V> {
        self.value.as_deref()
    }

    /// Number of real constructions, useful for deterministic complexity
    /// checks and application diagnostics.
    pub const fn builds(&self) -> u64 {
        self.builds
    }
}

/// Prefix-indexed vertical viewport heights: logarithmic first-visible lookup and early traversal
/// stop ensure retained offscreen content adds no paint or hit-test work.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewportFlow {
    heights: Box<[i32]>,
    ends: Box<[i32]>,
    total: i32,
}

impl ViewportFlow {
    pub fn new(heights: impl IntoIterator<Item = i32>) -> Self {
        let heights: Vec<i32> = heights.into_iter().map(|height| height.max(0)).collect();
        let mut total = 0_i32;
        let ends = heights
            .iter()
            .map(|height| {
                total = total.saturating_add(*height);
                total
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            heights: heights.into_boxed_slice(),
            ends,
            total,
        }
    }

    pub const fn total(&self) -> i32 {
        self.total
    }

    pub fn heights(&self) -> &[i32] {
        &self.heights
    }

    pub fn height_above(&self, index: usize) -> i32 {
        match index.checked_sub(1) {
            None => 0,
            Some(previous) => self.ends.get(previous).copied().unwrap_or(self.total),
        }
    }

    /// The item containing `offset` from the start of the flow. An offset on
    /// an exact boundary belongs to the following item.
    pub fn index_at(&self, offset: i32) -> usize {
        self.ends.partition_point(|end| *end <= offset.max(0))
    }

    /// Items intersecting the viewport, paired with their absolute top edge.
    pub fn visible(
        &self,
        band_top: i32,
        band_bottom: i32,
        offset_from_end: i32,
    ) -> VisibleFlow<'_> {
        let origin = band_bottom
            .saturating_sub(self.total)
            .saturating_add(offset_from_end);
        let relative_top = band_top.saturating_sub(origin);
        let index = self.ends.partition_point(|end| *end <= relative_top);
        VisibleFlow {
            flow: self,
            index,
            origin,
            band_bottom,
        }
    }
}

pub struct VisibleFlow<'a> {
    flow: &'a ViewportFlow,
    index: usize,
    origin: i32,
    band_bottom: i32,
}

impl Iterator for VisibleFlow<'_> {
    type Item = (usize, i32);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let index = self.index;
            let height = self.flow.heights.get(index).copied()?;
            let top = self.origin.saturating_add(self.flow.height_above(index));
            if top >= self.band_bottom {
                return None;
            }
            self.index = self.index.saturating_add(1);
            if height == 0 {
                continue;
            }
            return Some((index, top));
        }
    }
}

/// Coalesced redraw state: invalidations stay sticky until frame submission, collapsing multiple
/// changes while a compositor callback is outstanding instead of starting redundant raster work.
#[derive(Debug)]
pub struct FrameScheduler {
    dirty: Cell<bool>,
    revision: Cell<u64>,
    callback_pending: Cell<bool>,
    submitted_at: Cell<Option<Instant>>,
}

impl Default for FrameScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameScheduler {
    pub const fn new() -> Self {
        Self {
            dirty: Cell::new(true),
            revision: Cell::new(0),
            callback_pending: Cell::new(false),
            submitted_at: Cell::new(None),
        }
    }

    pub fn invalidate(&self) {
        self.revision.set(self.revision.get().wrapping_add(1));
        self.dirty.set(true);
    }

    /// Changes on every invalidation, even when a redraw is already owed.
    pub fn revision(&self) -> u64 {
        self.revision.get()
    }

    pub fn clear(&self) {
        self.dirty.set(false);
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty.get()
    }

    pub fn callback_pending(&self) -> bool {
        self.callback_pending.get()
    }

    pub fn should_draw(&self, configured: bool) -> bool {
        configured && self.is_dirty() && !self.callback_pending()
    }

    pub fn submitted(&self, now: Instant) {
        self.callback_pending.set(true);
        self.submitted_at.set(Some(now));
        self.dirty.set(false);
    }

    pub fn presented(&self, now: Instant) -> Option<Duration> {
        if !self.callback_pending.replace(false) {
            return None;
        }
        self.submitted_at
            .take()
            .map(|submitted| now.saturating_duration_since(submitted))
    }
}

#[derive(Debug, Default)]
pub struct LatestValue<T> {
    value: Option<T>,
    coalesced: u64,
}

impl<T> LatestValue<T> {
    pub fn replace(&mut self, value: T) {
        if self.value.replace(value).is_some() {
            self.coalesced = self.coalesced.saturating_add(1);
        }
    }

    pub fn take(&mut self) -> Option<T> {
        self.value.take()
    }

    pub fn clear(&mut self) {
        self.value = None;
    }

    pub const fn coalesced(&self) -> u64 {
        self.coalesced
    }
}

pub use seeddesk_ui_contract::ApplicationPhase;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ApplicationSample {
    pub phase: ApplicationPhase,
    pub count: u32,
    pub total: Duration,
    pub maximum: Duration,
}

struct ApplicationPerformance {
    counts: [Cell<u64>; ApplicationPhase::ALL.len()],
    totals_ns: [Cell<u64>; ApplicationPhase::ALL.len()],
    maxima_ns: [Cell<u64>; ApplicationPhase::ALL.len()],
    last_flush: Cell<Option<Instant>>,
}

impl ApplicationPerformance {
    fn new() -> Self {
        Self {
            counts: std::array::from_fn(|_| Cell::new(0)),
            totals_ns: std::array::from_fn(|_| Cell::new(0)),
            maxima_ns: std::array::from_fn(|_| Cell::new(0)),
            last_flush: Cell::new(None),
        }
    }

    fn record(&self, phase: ApplicationPhase, duration: Duration) {
        let index = phase.index();
        let elapsed = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
        self.counts[index].set(self.counts[index].get().saturating_add(1));
        self.totals_ns[index].set(self.totals_ns[index].get().saturating_add(elapsed));
        self.maxima_ns[index].set(self.maxima_ns[index].get().max(elapsed));
    }

    fn take_due(&self, now: Instant, interval: Duration) -> Option<Vec<ApplicationSample>> {
        let previous = self.last_flush.get();
        if previous.is_some_and(|last| now.saturating_duration_since(last) < interval) {
            return None;
        }
        self.last_flush.set(Some(now));
        let mut samples = Vec::with_capacity(ApplicationPhase::ALL.len());
        for phase in ApplicationPhase::ALL {
            let index = phase.index();
            let count = self.counts[index].replace(0);
            let total = self.totals_ns[index].replace(0);
            let maximum = self.maxima_ns[index].replace(0);
            if count == 0 {
                continue;
            }
            samples.push(ApplicationSample {
                phase,
                count: u32::try_from(count).unwrap_or(u32::MAX),
                total: Duration::from_nanos(total),
                maximum: Duration::from_nanos(maximum),
            });
        }
        Some(samples)
    }
}

thread_local! {
    static APPLICATION_PERFORMANCE: ApplicationPerformance = ApplicationPerformance::new();
}

/// Add one content-free timing to this application's process-local batch.
pub fn record_application_phase(phase: ApplicationPhase, duration: Duration) {
    APPLICATION_PERFORMANCE.with(|performance| performance.record(phase, duration));
}

pub struct ApplicationPhaseSpan {
    phase: ApplicationPhase,
    started: Instant,
}

impl Drop for ApplicationPhaseSpan {
    fn drop(&mut self) {
        record_application_phase(self.phase, crate::clock::measured_since(self.started));
    }
}

pub fn application_phase_span(phase: ApplicationPhase) -> ApplicationPhaseSpan {
    ApplicationPhaseSpan {
        phase,
        started: crate::clock::measurement(),
    }
}

/// Drain the application's fixed phase batches no more often than `interval`.
pub fn take_application_performance(
    now: Instant,
    interval: Duration,
) -> Option<Vec<ApplicationSample>> {
    APPLICATION_PERFORMANCE.with(|performance| performance.take_due(now, interval))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonState {
    Disabled,
    Idle,
    Hovered,
    Pressed,
}

impl ButtonState {
    pub const fn from_pointer(enabled: bool, hovered: bool, pressed: bool) -> Self {
        if !enabled {
            Self::Disabled
        } else if hovered && pressed {
            Self::Pressed
        } else if hovered {
            Self::Hovered
        } else {
            Self::Idle
        }
    }

    pub const fn pointer_icon(self) -> PointerIcon {
        match self {
            Self::Hovered | Self::Pressed => PointerIcon::Hand,
            Self::Disabled | Self::Idle => PointerIcon::Default,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PointerIcon {
    #[default]
    Default,
    Hand,
}

/// Apply SeedDesk's standard button-hover tint to one channel: moves 1/8 of the remaining distance
/// toward white so hover is visible without losing color identity or needing per-theme colors.
pub const fn hover_tint_channel(channel: u8) -> u8 {
    let channel = channel as u16;
    let lift = (u8::MAX as u16 - channel).div_ceil(8);
    (channel + lift) as u8
}

pub const fn hover_tint_argb(color: u32) -> u32 {
    let alpha = color & 0xff00_0000;
    let red = hover_tint_channel(((color >> 16) & 0xff) as u8) as u32;
    let green = hover_tint_channel(((color >> 8) & 0xff) as u8) as u32;
    let blue = hover_tint_channel((color & 0xff) as u8) as u32;
    alpha | (red << 16) | (green << 8) | blue
}

/// Surface-wide primary-pointer grab for buttons: press arms the target under it, moving away
/// retains the grab (restoring on return), and release activates only if still on the same button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ButtonInteraction<T> {
    armed: Option<T>,
}

impl<T> Default for ButtonInteraction<T> {
    fn default() -> Self {
        Self { armed: None }
    }
}

impl<T: Eq> ButtonInteraction<T> {
    pub const fn new() -> Self {
        Self { armed: None }
    }

    pub const fn armed(&self) -> Option<&T> {
        self.armed.as_ref()
    }

    pub fn press(&mut self, target: Option<T>) -> bool {
        let changed = self.armed.as_ref() != target.as_ref();
        self.armed = target;
        changed
    }

    pub fn release(&mut self, target: Option<&T>) -> Option<T> {
        self.armed.take().filter(|armed| Some(armed) == target)
    }

    pub fn cancel(&mut self) -> bool {
        self.armed.take().is_some()
    }

    pub fn state(&self, target: &T, hovered: Option<&T>, enabled: bool) -> ButtonState {
        if !enabled {
            ButtonState::Disabled
        } else if self.armed.as_ref() == Some(target) && hovered == Some(target) {
            ButtonState::Pressed
        } else if hovered == Some(target) {
            ButtonState::Hovered
        } else {
            ButtonState::Idle
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        hover_tint_argb, hover_tint_channel, ApplicationPerformance, ApplicationPhase,
        ButtonInteraction, ButtonState, FrameScheduler, LatestValue, PointerIcon, RetainedViewport,
        ViewportFlow,
    };
    use std::{cell::Cell, time::Duration};

    #[test]
    fn one_revision_builds_one_projection_for_every_consumer() {
        let mut viewport = RetainedViewport::default();
        let constructions = Cell::new(0_u32);
        for _ in 0..20 {
            let snapshot = viewport.snapshot(7_u64, || {
                constructions.set(constructions.get() + 1);
                vec![1, 2, 3]
            });
            assert_eq!(&*snapshot, &[1, 2, 3]);
        }
        assert_eq!(constructions.get(), 1);
        assert_eq!(viewport.builds(), 1);

        viewport.snapshot(8, || {
            constructions.set(constructions.get() + 1);
            vec![4]
        });
        viewport.release();
        viewport.snapshot(8, || {
            constructions.set(constructions.get() + 1);
            vec![5]
        });
        assert_eq!(constructions.get(), 3);
    }

    #[test]
    fn visibility_skips_directly_to_the_viewport() {
        let flow = ViewportFlow::new(std::iter::repeat_n(20, 100_000));
        assert_eq!(flow.height_above(0), 0);
        assert_eq!(flow.height_above(1), 20);
        assert_eq!(flow.height_above(100_001), flow.total());
        let visible = flow
            .visible(0, 100, 1_999_900)
            .collect::<Vec<(usize, i32)>>();
        assert_eq!(visible, vec![(0, 0), (1, 20), (2, 40), (3, 60), (4, 80)]);

        let middle = flow.visible(0, 100, 1_000_000).collect::<Vec<_>>();
        assert_eq!(middle.len(), 5);
        assert_eq!(middle[0].0, 49_995);

        let empty = ViewportFlow::new([20, 0, 20]);
        assert_eq!(
            empty.visible(0, 40, 0).collect::<Vec<_>>(),
            vec![(0, 0), (2, 20)]
        );
    }

    #[test]
    fn redraws_and_motion_are_coalesced_without_losing_the_latest_state() {
        let frames = FrameScheduler::new();
        let revision = frames.revision();
        frames.invalidate();
        assert_ne!(frames.revision(), revision);
        let revision = frames.revision();
        frames.invalidate();
        assert_ne!(frames.revision(), revision);
        let now = crate::clock::behaviour();
        assert!(frames.should_draw(true));
        frames.submitted(now);
        for _ in 0..100 {
            frames.invalidate();
        }
        assert!(!frames.should_draw(true));
        assert_eq!(
            frames.presented(now + Duration::from_millis(4)),
            Some(Duration::from_millis(4))
        );
        assert!(frames.should_draw(true));

        let mut motion = LatestValue::default();
        for value in 0..100 {
            motion.replace(value);
        }
        assert_eq!(motion.coalesced(), 99);
        assert_eq!(motion.take(), Some(99));
        assert_eq!(motion.take(), None);
    }

    #[test]
    fn application_phase_batches_are_fixed_bounded_and_interval_driven() {
        let performance = ApplicationPerformance::new();
        let now = crate::clock::behaviour();
        performance.record(ApplicationPhase::Paint, Duration::from_micros(30));
        performance.record(ApplicationPhase::Paint, Duration::from_micros(70));
        let samples = performance
            .take_due(now, Duration::from_secs(1))
            .expect("first batch is due");
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].phase, ApplicationPhase::Paint);
        assert_eq!(samples[0].count, 2);
        assert_eq!(samples[0].total, Duration::from_micros(100));
        assert_eq!(samples[0].maximum, Duration::from_micros(70));
        assert!(performance
            .take_due(now + Duration::from_millis(999), Duration::from_secs(1))
            .is_none());
        assert!(performance
            .take_due(now + Duration::from_secs(1), Duration::from_secs(1))
            .expect("next batch is due")
            .is_empty());
    }

    #[test]
    fn release_activates_only_the_button_the_press_armed() {
        let mut buttons = ButtonInteraction::default();
        buttons.press(Some(1));
        assert_eq!(buttons.release(Some(&1)), Some(1));
        buttons.press(Some(1));
        assert_eq!(buttons.release(Some(&2)), None);
    }

    #[test]
    fn moving_off_and_back_preserves_the_grab() {
        let mut buttons = ButtonInteraction::default();
        buttons.press(Some(1));
        assert_eq!(buttons.state(&1, None, true), ButtonState::Idle);
        assert_eq!(buttons.state(&1, Some(&1), true), ButtonState::Pressed);
        assert_eq!(buttons.release(Some(&1)), Some(1));
    }

    #[test]
    fn cancellation_and_disabled_visuals_are_explicit() {
        let mut buttons = ButtonInteraction::default();
        buttons.press(Some(1));
        assert!(buttons.cancel());
        assert_eq!(buttons.release(Some(&1)), None);
        assert_eq!(buttons.state(&1, Some(&1), false), ButtonState::Disabled);
    }

    #[test]
    fn pointer_facts_have_one_standard_button_state_and_shape() {
        assert_eq!(
            ButtonState::from_pointer(true, true, false),
            ButtonState::Hovered
        );
        assert_eq!(
            ButtonState::from_pointer(true, true, true),
            ButtonState::Pressed
        );
        assert_eq!(
            ButtonState::from_pointer(false, true, true),
            ButtonState::Disabled
        );
        assert_eq!(ButtonState::Hovered.pointer_icon(), PointerIcon::Hand);
        assert_eq!(ButtonState::Pressed.pointer_icon(), PointerIcon::Hand);
        assert_eq!(ButtonState::Idle.pointer_icon(), PointerIcon::Default);
        assert_eq!(ButtonState::Disabled.pointer_icon(), PointerIcon::Default);
    }

    #[test]
    fn standard_hover_tint_lifts_channels_and_preserves_alpha() {
        assert_eq!(hover_tint_channel(0), 32);
        assert_eq!(hover_tint_channel(128), 144);
        assert_eq!(hover_tint_channel(255), 255);
        assert_eq!(hover_tint_argb(0x8040_80ff), 0x8058_90ff);
    }
}
