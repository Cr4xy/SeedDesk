use super::*;
use crate::{themed, themed_fraction, themed_text};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// The yellow the attention sign is filled in, and the dark its mark is cut
/// out of that fill in — the header's own fill, so the mark reads as a hole
/// in the sign rather than as a second shape drawn over it.
pub(crate) fn attention_badge_color() -> Color {
    themed(|palette| palette.sidebar.attention_sign)
}
pub(crate) fn attention_badge_mark_color() -> Color {
    themed(|palette| palette.sidebar.attention_sign_mark)
}
/// Triangle half-extents (7.7) and corner radius; rounding grows the shape outward in every
/// direction, so the drawn triangle sits 3 logical pixels inside its square on all sides.
pub(crate) const ATTENTION_SIGN_HALF_HEIGHT: f32 = 7.7;
pub(crate) const ATTENTION_SIGN_HALF_WIDTH: f32 = 7.7;
pub(crate) fn attention_sign_corner() -> f32 {
    themed_fraction(|shape| shape.sidebar.attention_sign)
}
/// Exclamation bar (-2.0..1.4) and dot geometry; the bar hangs above the triangle's center because
/// interior width narrows toward the apex.
pub(crate) const ATTENTION_MARK_TOP: f32 = -2.0;
pub(crate) const ATTENTION_MARK_BOTTOM: f32 = 1.4;
pub(crate) const ATTENTION_MARK_HALF_THICKNESS: f32 = 1.05;
pub(crate) const ATTENTION_MARK_DOT_DROP: f32 = 4.9;
pub(crate) fn attention_mark_dot_radius() -> f32 {
    themed_fraction(|shape| shape.sidebar.attention_mark_dot)
}
/// Quiet sign color in header furniture grey: avoids a false-alarm yellow claim when no chats wait
/// while staying clear of both the dark header and light slash.
pub(crate) fn attention_sign_quiet_color() -> Color {
    themed(|palette| palette.sidebar.attention_sign_quiet)
}
/// Silenced slash geometry: reach (8.5) extends past the triangle so it reads as drawn across
/// rather than a crack, and the dark gap (2.1) prevents merging into the yellow.
pub(crate) const ATTENTION_SLASH_REACH: f32 = 8.5;
pub(crate) const ATTENTION_SLASH_HALF_THICKNESS: f32 = 1.0;
pub(crate) const ATTENTION_SLASH_GAP_HALF_THICKNESS: f32 = 2.1;
/// The stroke is drawn in the light the window controls beside it carry their
/// glyphs in, so a struck-through sign reads as one more mark of that control
/// row rather than as a second yellow shape competing with the warning.
pub(crate) fn attention_slash_color() -> Color {
    themed(|palette| palette.header.window_control_glyph)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChatAttentionState {
    /// The fan-out this chat belongs to, parsed losslessly from the durable
    /// 32-hex group identity. Chats without a group were started on their
    /// own and never wait for an unrelated chat to finish.
    pub(crate) group: Option<u128>,
    pub(crate) archived: bool,
    pub(crate) deleting: bool,
    /// A trusted card stands unanswered in this chat — a requested chat or a
    /// requested raw diagnostic snapshot — and only its human can answer it.
    pub(crate) pending_confirmation: bool,
    /// A provider question still needs a reply, even if independent agent
    /// work is continuing in this chat or another member of its group.
    pub(crate) pending_question: bool,
    /// Another chat asked the Mutator to prepare this one, and nobody has
    /// started its opening yet. A manually prepared opening leaves this false.
    pub(crate) handed_off: bool,
    /// At least one message has entered this conversation for an agent. A
    /// prepared opening that has never been sent leaves this false.
    pub(crate) started: bool,
    /// Something is running in the chat that will carry on without its human.
    pub(crate) working: bool,
    /// The reader has put the next agent turn in motion, through a message or
    /// a mixed-model handover, but this window has not observed it running yet.
    pub(crate) dispatching: bool,
    /// The message field already holds the beginning of the reader's next
    /// reply. That reader is answering the ordinary idle chat now, before the
    /// completed message is sent and becomes a dispatch.
    pub(crate) answering: bool,
    /// This chat is excluded from attention, either because its reader
    /// excused it or because it is waiting out a provider limit and will
    /// continue without them.
    pub(crate) excused: bool,
    pub(crate) merge: Option<ChatMergeIndicator>,
    /// Auto-merge mode is active and the Mutator is merging the accepted commit itself; no merge
    /// indicator is shown yet, but no user press is needed (see
    /// [`ChatEntry::merges_automatically`]).
    pub(crate) merging_automatically: bool,
    /// The chat carries the Merge Manager's automatic repair with nobody
    /// involved, so its agent coming to rest is the Mutator's to act on. See
    /// [`ChatEntry::repairs_unattended`].
    pub(crate) repairing_unattended: bool,
    /// Started and still steered by a coordinator (no user messages written); resting belongs to
    /// the coordinator, and only user-only prompts call the person (see [`chat_wants_attention`]).
    pub(crate) coordinated: bool,
    /// The chat's own identity, parsed losslessly from its 32 hex digits, by
    /// which the chats below it in a coordinator tree name it.
    pub(crate) chat: Option<u128>,
    /// Coordinator that started the chat, kept even after user takeover; links the tree so any
    /// active descendant keeps a resting ancestor coordinator quiet (see [`chats_need_attention`]).
    pub(crate) started_by: Option<u128>,
    /// True while waiting less than [`ATTENTION_SETTLE`] without a break: hides the chat from the
    /// sign, walk, and subscribers while still holding its fan-out and coordinator tree (see
    /// [`AttentionSettling`]).
    pub(crate) settling: bool,
}

/// Uses the same snapshot, generation, and rules as sidebar rows so indicators, `manager_reachable`
/// auto-merge, and unattended-repair flags never disagree.
/// Walks snapshot proposals once for the whole list instead of per chat (~50% of window work at
/// 1,600 chats).
pub(crate) fn chats_attention_states<'a>(
    chats: impl IntoIterator<Item = &'a ChatEntry>,
    snapshot: Option<&ManagerSnapshot>,
    running: RunningGeneration<'_>,
    manager_reachable: bool,
) -> Vec<ChatAttentionState> {
    let stages = snapshot.map(proposal_stages_by_chat).unwrap_or_default();
    chats
        .into_iter()
        .map(|entry| {
            chat_attention_state(
                entry,
                ChatMergeIndicator::for_stages(
                    stages.get(entry.identity()).copied().unwrap_or_default(),
                    entry.chat.merged.is_some(),
                    chat_change_is_running(entry, running),
                ),
                entry.merges_automatically(snapshot, manager_reachable),
                entry.repairs_unattended(snapshot),
            )
        })
        .collect()
}

pub(crate) fn chat_attention_state(
    entry: &ChatEntry,
    merge: Option<ChatMergeIndicator>,
    merging_automatically: bool,
    repairing_unattended: bool,
) -> ChatAttentionState {
    let started = entry.chat.has_agent_input();
    ChatAttentionState {
        group: entry
            .chat
            .group
            .as_deref()
            .and_then(|group| u128::from_str_radix(group, 16).ok()),
        archived: entry.chat.archived,
        deleting: entry.chat.deleting,
        pending_confirmation: entry.awaits_trusted_decision(),
        // A question another chat holds first waits for that chat, not for
        // the person: it asks for nobody's attention until it reaches them.
        pending_question: entry
            .shared
            .questions
            .iter()
            .any(crate::questions::QuestionCard::waits_for_person),
        // The durable descent marker is written only for an approved
        // Prepare-chat handoff. A person staging an opening in this chat does
        // not write one, so their own unsent work never raises the sign.
        handed_off: !started && entry.chat.spawned_by.is_some(),
        started,
        working: entry.agent_is_running(),
        dispatching: entry.turn_is_on_its_way(),
        answering: !entry.chat.input.text().is_empty(),
        excused: entry.chat.excuse.is_some() || entry.chat.status.waits_for_provider(),
        merge,
        merging_automatically,
        repairing_unattended,
        // A child the person wrote into is theirs, and calls them like any
        // other chat.
        coordinated: entry
            .chat
            .child
            .as_ref()
            .is_some_and(|child| !child.is_taken_over()),
        chat: u128::from_str_radix(entry.identity(), 16).ok(),
        started_by: entry
            .chat
            .child
            .as_ref()
            .and_then(|child| u128::from_str_radix(&child.parent, 16).ok()),
        // Only the window knows how long the chat has been waiting; see
        // [`AttentionSettling::apply`].
        settling: false,
    }
}

/// Per-chat attention predicate (fan-out group suppression wraps it externally): `excused` (manual
/// or usage-limited) overrides all, while cards/questions override `working`/`answering` because
/// blocked agents stay `working` and drafts cannot answer cards.
/// `dispatching` bridges log-vs-poll and mixed-model handover lag; `merge`,
/// `merging_automatically`, `repairing_unattended`, and `coordinated` defer to
/// Mutator/manager/coordinator handling.
pub(crate) const fn chat_wants_attention(state: ChatAttentionState) -> bool {
    !state.excused
        && (state.pending_confirmation
            || (state.pending_question && !state.archived && !state.deleting)
            || ((state.started || state.handed_off)
                && !state.coordinated
                && !state.archived
                && !state.deleting
                && !state.working
                && !state.dispatching
                && !state.answering
                && state.merge.is_none()
                && !state.merging_automatically
                && !state.repairing_unattended))
}

/// What is still moving under its own power among a list of chats: the
/// fan-out groups and the coordinator trees whose chats a finished chat
/// waits for before it calls its person.
#[derive(Debug, Default)]
struct StillWorking {
    /// The fan-out groups with a non-archived member still moving.
    groups: BTreeSet<u128>,
    /// Every coordinator with a chat still moving anywhere below it.
    coordinators: BTreeSet<u128>,
}

/// Whether a chat makes automatic progress (`working` including parked agents, or `dispatching`) to
/// hold its fan-out or coordinator tree quiet.
/// Excludes `archived`, `deleting`, and `pending_confirmation` (the provider is technically
/// `working` inside the card request, not making progress).
const fn moves_on_its_own(state: ChatAttentionState) -> bool {
    !state.archived
        && !state.deleting
        && !state.pending_confirmation
        && (state.working || state.dispatching)
}

/// Finds active fan-out groups and coordinator trees: any active descendant keeps ancestor
/// coordinators quiet because its report wakes them.
/// A user-taken-over chat cuts the upward tree walk (matching Test Worker Pool): its children still
/// quiet it, not coordinators above it.
fn attention_still_working(states: impl Iterator<Item = ChatAttentionState>) -> StillWorking {
    let states: Vec<ChatAttentionState> = states.collect();
    let started_by: BTreeMap<u128, u128> = states
        .iter()
        .filter_map(|state| Some((state.chat?, state.started_by?)))
        .collect();
    let coordinated: BTreeSet<u128> = states
        .iter()
        .filter(|state| state.coordinated)
        .filter_map(|state| state.chat)
        .collect();
    let mut still = StillWorking::default();
    for state in states.iter().filter(|state| moves_on_its_own(**state)) {
        if let Some(group) = state.group {
            still.groups.insert(group);
        }
        if !state.coordinated {
            continue;
        }
        // Bounded by the list, so records naming each other in a ring end
        // the walk.
        let mut above = state.started_by;
        for _ in 0..states.len() {
            let Some(coordinator) = above else {
                break;
            };
            if !still.coordinators.insert(coordinator) {
                break;
            }
            // A chat the person took over ends its coordinator's tree.
            if !coordinated.contains(&coordinator) {
                break;
            }
            above = started_by.get(&coordinator).copied();
        }
    }
    still
}

/// Checks whether a chat wants attention after accounting for active fan-outs and coordinator
/// subtrees; pending cards/questions bypass group and tree suppression.
/// A `settling` chat (< `ATTENTION_SETTLE`) never counts yet, regardless of what it waits for.
fn chat_wants_group_attention(state: ChatAttentionState, still: &StillWorking) -> bool {
    !state.settling
        && chat_wants_attention(state)
        && (state.pending_question
            || state.pending_confirmation
            || (state
                .group
                .is_none_or(|group| !still.groups.contains(&group))
                && state
                    .chat
                    .is_none_or(|chat| !still.coordinators.contains(&chat))))
}

/// Returns whether any chat should raise the title-bar attention sign; clones `states` (cheap view
/// over projected state) to find active fan-outs and trees before checking waiting chats.
pub(crate) fn chats_need_attention(
    mut states: impl Iterator<Item = ChatAttentionState> + Clone,
) -> bool {
    let still_working = attention_still_working(states.clone());
    states.any(|state| chat_wants_group_attention(state, &still_working))
}

/// Debounces transient async mismatches between host status, log, and manager snapshots.
pub(crate) const ATTENTION_SETTLE: Duration = Duration::from_secs(10);

/// Tracks when each waiting chat began waiting without interruption; any non-waiting break forgets
/// it to restart `ATTENTION_SETTLE`, and unseen chats start unsettled.
#[derive(Debug, Default)]
pub(crate) struct AttentionSettling {
    since: BTreeMap<u128, Instant>,
    /// The chats the last observation counted, to tell when that changes.
    counted: BTreeSet<u128>,
}

impl AttentionSettling {
    /// Record which of these chats wait for their person at `now`. Answers
    /// whether the chats counted as waiting changed since the last
    /// observation, so the sign is drawn again and subscribers are told.
    pub(crate) fn observe(
        &mut self,
        states: impl Iterator<Item = ChatAttentionState> + Clone,
        now: Instant,
    ) -> bool {
        let still_working = attention_still_working(states.clone());
        let waiting: BTreeSet<u128> = states
            .filter(|state| chat_wants_group_attention(*state, &still_working))
            .filter_map(|state| state.chat)
            .collect();
        self.since.retain(|chat, _| waiting.contains(chat));
        for chat in waiting {
            self.since.entry(chat).or_insert(now);
        }
        let counted = self.settled(now);
        let changed = counted != self.counted;
        self.counted = counted;
        changed
    }

    /// Mark the chats that have not been waiting for [`ATTENTION_SETTLE`] as
    /// still settling. A chat without a readable identity cannot be followed
    /// and is counted at once, as it was before anything settled.
    pub(crate) fn apply(&self, states: &mut [ChatAttentionState], now: Instant) {
        for state in states {
            state.settling = state.chat.is_some_and(|chat| !self.has_settled(chat, now));
        }
    }

    /// When the next recorded chat finishes settling, for the turn's wait.
    pub(crate) fn deadline(&self, now: Instant) -> Option<Instant> {
        self.since
            .values()
            .map(|since| *since + ATTENTION_SETTLE)
            .filter(|due| *due > now)
            .min()
    }

    fn has_settled(&self, chat: u128, now: Instant) -> bool {
        self.since
            .get(&chat)
            .is_some_and(|since| now.saturating_duration_since(*since) >= ATTENTION_SETTLE)
    }

    fn settled(&self, now: Instant) -> BTreeSet<u128> {
        self.since
            .keys()
            .copied()
            .filter(|chat| self.has_settled(*chat, now))
            .collect()
    }
}

/// Checks if a chat would want attention once idle by delegating to `chat_wants_attention` with
/// `working`/`dispatching` cleared, preventing sign and summary divergence.
/// Excludes excused, archived, deleting, drafting, merge, and unattended-repair chats, while
/// keeping unstarted handoffs eligible.
pub(crate) const fn chat_could_want_attention(state: ChatAttentionState) -> bool {
    let mut settled = state;
    settled.working = false;
    settled.dispatching = false;
    chat_wants_attention(settled)
}

/// Checks if an eligible chat has automatic work in flight (`working`/`dispatching`, excluding
/// `pending_confirmation`) by clearing `merge`/`merging_automatically`/`repairing_unattended`
/// before calling `chat_could_want_attention`.
/// A merge marker (e.g. `Active` or `Canon`) suppresses the sign at rest, but a live follow-up turn
/// in that chat still keeps the summary below all-waiting.
const fn chat_moves_without_attention(state: ChatAttentionState) -> bool {
    if state.pending_confirmation || (!state.working && !state.dispatching) {
        return false;
    }
    let mut settled = state;
    settled.working = false;
    settled.dispatching = false;
    settled.merge = None;
    settled.merging_automatically = false;
    settled.repairing_unattended = false;
    chat_wants_attention(settled)
}

/// Whether this chat belongs in the attention feed's all-waiting comparison.
const fn chat_is_attention_eligible(state: ChatAttentionState) -> bool {
    chat_could_want_attention(state) || chat_moves_without_attention(state)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(test)]
pub(crate) enum AttentionLevel {
    Quiet,
    Some,
    All,
}

pub(crate) fn attention_snapshot(
    states: impl Iterator<Item = ChatAttentionState> + Clone,
) -> seeddesk_core::mutator_events::Snapshot {
    let still_working = attention_still_working(states.clone());
    let mut snapshot = seeddesk_core::mutator_events::Snapshot::default();
    for state in states {
        if chat_is_attention_eligible(state) {
            snapshot.eligible += 1;
            if chat_wants_group_attention(state, &still_working) {
                snapshot.waiting += 1;
            }
        }
    }
    snapshot
}

/// Builds the subscriber snapshot: silencing tells subscribers zero chats wait (the person
/// acknowledged), while eligible in-flight work is still counted truthfully.
pub(crate) fn attention_snapshot_published(
    states: impl Iterator<Item = ChatAttentionState> + Clone,
    silence: AttentionSilence,
) -> seeddesk_core::mutator_events::Snapshot {
    let mut snapshot = attention_snapshot(states);
    if silence.silenced() {
        snapshot.waiting = 0;
    }
    snapshot
}

#[cfg(test)]
pub(crate) fn attention_level(
    states: impl Iterator<Item = ChatAttentionState> + Clone,
) -> AttentionLevel {
    let snapshot = attention_snapshot(states);
    if snapshot.waiting == 0 {
        AttentionLevel::Quiet
    } else if snapshot.waiting == snapshot.eligible {
        AttentionLevel::All
    } else {
        AttentionLevel::Some
    }
}

/// Whether chats need attention and whether the person silenced the sign.
/// The sign is always present in the Mutator header; only waiting chats make
/// it yellow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttentionSign {
    /// No chat needs attention; the silence choice remains reachable.
    Quiet,
    /// Chats are waiting for their human, and subscribers are told so.
    Waiting,
    /// Chats are waiting, silenced for five minutes: one stroke.
    WaitingSilenced,
    /// No chat is waiting, silenced for five minutes.
    Silenced,
    /// Chats are waiting, silenced until enabled again: an X.
    WaitingDisabled,
    /// No chat is waiting, silenced until enabled again.
    Disabled,
}

impl AttentionSign {
    /// Whether chats are waiting behind this sign. That is what a primary
    /// press walks and what the warning's yellow claims.
    pub(crate) const fn walks_waiting_chats(self) -> bool {
        matches!(
            self,
            Self::Waiting | Self::WaitingSilenced | Self::WaitingDisabled
        )
    }

    pub(crate) const fn silenced(self) -> bool {
        matches!(
            self,
            Self::WaitingSilenced | Self::Silenced | Self::WaitingDisabled | Self::Disabled
        )
    }

    pub(crate) const fn disabled_until_enabled(self) -> bool {
        matches!(self, Self::WaitingDisabled | Self::Disabled)
    }
}

pub(crate) fn attention_sign_shown(
    states: impl Iterator<Item = ChatAttentionState> + Clone,
    silence: AttentionSilence,
) -> Option<AttentionSign> {
    Some(match (chats_need_attention(states), silence) {
        (true, AttentionSilence::Enabled) => AttentionSign::Waiting,
        (true, AttentionSilence::Temporary(_)) => AttentionSign::WaitingSilenced,
        (true, AttentionSilence::UntilEnabled) => AttentionSign::WaitingDisabled,
        (false, AttentionSilence::Enabled) => AttentionSign::Quiet,
        (false, AttentionSilence::Temporary(_)) => AttentionSign::Silenced,
        (false, AttentionSilence::UntilEnabled) => AttentionSign::Disabled,
    })
}

/// The positions of every chat waiting for its human, pending cards and questions
/// first and sidebar order within each group, out of
/// chats whose states arrive in chat order.
pub(crate) fn chats_wanting_attention(
    states: impl Iterator<Item = ChatAttentionState> + Clone,
) -> Vec<usize> {
    // Which chats are waiting is asked once, of the same predicate the sign
    // itself asks, so an excuse cannot silence the count and still leave the
    // chat in the walk.
    let still_working = attention_still_working(states.clone());
    let waiting = states
        .enumerate()
        .filter(|(_, state)| chat_wants_group_attention(*state, &still_working))
        .collect::<Vec<_>>();
    waiting
        .iter()
        .filter(|(_, state)| state.pending_confirmation || state.pending_question)
        .chain(
            waiting
                .iter()
                .filter(|(_, state)| !state.pending_confirmation && !state.pending_question),
        )
        .map(|(position, _)| *position)
        .collect()
}

/// Picks the next waiting chat after `active` (wrapping), or if `active` is absent, the first
/// waiting chat with higher sidebar position (else the first entry).
/// Anchored on the currently open chat rather than a remembered cursor so manual selection or state
/// changes never leave the walk stale.
pub(crate) fn next_attention_chat(waiting: &[usize], active: Option<usize>) -> Option<usize> {
    if let Some(index) = active.and_then(|active| waiting.iter().position(|chat| *chat == active)) {
        return waiting.get((index + 1) % waiting.len()).copied();
    }
    active
        .and_then(|active| waiting.iter().copied().find(|position| *position > active))
        .or_else(|| waiting.first().copied())
}

/// Where the number of waiting chats stands: the clear columns the title bar always keeps between
/// the sign and the window controls, so a count that comes, goes or grows moves nothing.
pub(crate) fn attention_count_area(width: u32) -> Area {
    let sign = attention_badge_area(width);
    let left = sign.x + sign.width;
    let height = sign.height * 2 / 3;
    Area {
        x: left,
        y: sign.y + (sign.height - height) / 2,
        width: window_control_area(width, WindowControl::Minimize).x - ATTENTION_COUNT_GAP - left,
        height,
    }
}

/// The sign and its number are one control.
pub(crate) fn attention_press_area(width: u32) -> Area {
    let sign = attention_badge_area(width);
    let count = attention_count_area(width);
    Area {
        width: count.x + count.width - sign.x,
        ..sign
    }
}

const ATTENTION_COUNT_GAP: i32 = 2;

/// How many chats wait, as short as the title bar has room for.
pub(crate) fn attention_count_label(waiting: usize) -> Option<String> {
    match waiting {
        0 => None,
        1..=99 => Some(waiting.to_string()),
        _ => Some("99+".to_owned()),
    }
}

fn render_attention_count(canvas: &mut Canvas<'_>, font: &Font, width: i32, waiting: usize) {
    let Some(label) = attention_count_label(waiting) else {
        return;
    };
    let area = attention_count_area(u32::try_from(width).unwrap_or(u32::MAX));
    // The title bar keeps its size at every text size, so the number is
    // fitted to its place instead of growing out of it.
    let wanted = themed_text(|typography| typography.sidebar.archive_count);
    let room = (area.width - 2) as f32;
    let mut size = wanted.min(area.height as f32 - 2.0);
    size *= (room / text_width(font, &label, size).max(1.0)).min(1.0);
    rounded_rect(
        canvas,
        area.x,
        area.y,
        area.width,
        area.height,
        area.height / 2,
        attention_badge_color(),
    );
    let digit = font.metrics('0', size);
    let height = i32::try_from(digit.height).unwrap_or(0);
    draw_text(
        canvas,
        font,
        area.x + ((area.width as f32 - text_width(font, &label, size)) / 2.0).round() as i32,
        area.y + area.height / 2 + digit.ymin + height / 2,
        &label,
        size,
        attention_badge_mark_color(),
    );
}

/// Draws the title-bar attention sign left of the window controls and lights up on hover because
/// clicking walks waiting chats.
/// Silenced+waiting keeps its yellow triangle (adding the slash or X only to mark suppressed
/// subscribers); silenced+quiet turns grey as an un-silence switch.
/// `waiting_count` is how many chats a press walks, silenced or not.
pub(crate) fn render_attention_badge(
    canvas: &mut Canvas<'_>,
    font: &Font,
    width: i32,
    hovered: bool,
    sign: AttentionSign,
    waiting_count: usize,
) {
    render_attention_count(canvas, font, width, waiting_count);
    let area = attention_badge_area(u32::try_from(width).unwrap_or(u32::MAX));
    skins::on(canvas).button(
        area,
        &looks::sidebar::attention_sign(window_control_hover_color()),
        State::REST.hovered(hovered),
    );
    let center_x = area.x as f32 + area.width as f32 / 2.0;
    let center_y = area.y as f32 + area.height as f32 / 2.0;
    let fill = if sign.walks_waiting_chats() {
        attention_badge_color()
    } else {
        attention_sign_quiet_color()
    };
    let sign_corner = attention_sign_corner();
    blend_shape(
        canvas,
        area,
        0,
        header_height(crate::DEFAULT_SIDEBAR_WIDTH, crate::INITIAL_WIDTH),
        fill,
        &[center_x, center_y],
        |x, y| {
            triangle_distance(
                x,
                y,
                [
                    (center_x, center_y - ATTENTION_SIGN_HALF_HEIGHT),
                    (
                        center_x - ATTENTION_SIGN_HALF_WIDTH,
                        center_y + ATTENTION_SIGN_HALF_HEIGHT,
                    ),
                    (
                        center_x + ATTENTION_SIGN_HALF_WIDTH,
                        center_y + ATTENTION_SIGN_HALF_HEIGHT,
                    ),
                ],
            ) - sign_corner
        },
    );
    let dot_radius = attention_mark_dot_radius();
    // The mark is cut into the sign, so high contrast presents it as an area
    // against the sign's mark: under either scheme the two keep apart.
    canvas.inked(seeddesk_ui::appearance::Ink::Fill, |canvas| {
        blend_shape(
            canvas,
            area,
            0,
            header_height(crate::DEFAULT_SIDEBAR_WIDTH, crate::INITIAL_WIDTH),
            attention_badge_mark_color(),
            &[center_x, center_y],
            |x, y| {
                segment_distance(
                    x,
                    y,
                    (center_x, center_y + ATTENTION_MARK_TOP),
                    (center_x, center_y + ATTENTION_MARK_BOTTOM),
                    ATTENTION_MARK_HALF_THICKNESS,
                )
                .min(circle_distance(
                    x,
                    y,
                    center_x,
                    center_y + ATTENTION_MARK_DOT_DROP,
                    dot_radius,
                ))
            },
        );
    });
    if sign.silenced() {
        // Paint the header-fill gap before the light slash/X so a dark hairline separates the
        // stroke from the yellow triangle.
        let cross = sign.disabled_until_enabled();
        let slash = |canvas: &mut Canvas<'_>, color: Color, half_thickness: f32| {
            blend_shape(
                canvas,
                area,
                0,
                header_height(crate::DEFAULT_SIDEBAR_WIDTH, crate::INITIAL_WIDTH),
                color,
                &[
                    center_x,
                    center_y,
                    half_thickness,
                    f32::from(u8::from(cross)),
                ],
                |x, y| {
                    let falling = segment_distance(
                        x,
                        y,
                        (
                            center_x - ATTENTION_SLASH_REACH,
                            center_y - ATTENTION_SLASH_REACH,
                        ),
                        (
                            center_x + ATTENTION_SLASH_REACH,
                            center_y + ATTENTION_SLASH_REACH,
                        ),
                        half_thickness,
                    );
                    if cross {
                        falling.min(segment_distance(
                            x,
                            y,
                            (
                                center_x - ATTENTION_SLASH_REACH,
                                center_y + ATTENTION_SLASH_REACH,
                            ),
                            (
                                center_x + ATTENTION_SLASH_REACH,
                                center_y - ATTENTION_SLASH_REACH,
                            ),
                            half_thickness,
                        ))
                    } else {
                        falling
                    }
                },
            );
        };
        canvas.inked(seeddesk_ui::appearance::Ink::Fill, |canvas| {
            slash(
                canvas,
                attention_badge_mark_color(),
                ATTENTION_SLASH_GAP_HALF_THICKNESS,
            );
        });
        slash(
            canvas,
            attention_slash_color(),
            ATTENTION_SLASH_HALF_THICKNESS,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn a_chat_waits_for_its_human_only_while_it_is_listed_idle_and_unsettled() {
        let waiting = ChatAttentionState {
            group: None,
            archived: false,
            deleting: false,
            pending_confirmation: false,
            pending_question: false,
            handed_off: false,
            started: true,
            working: false,
            dispatching: false,
            answering: false,
            excused: false,
            merge: None,
            merging_automatically: false,
            repairing_unattended: false,
            coordinated: false,
            chat: None,
            started_by: None,
            settling: false,
        };
        assert!(
            chat_wants_attention(waiting),
            "a listed chat running nothing, with no proposal of its own queued or landed, is \
             exactly what the sign stands for"
        );
        let untouched = ChatAttentionState {
            started: false,
            ..waiting
        };
        assert!(
            !chat_wants_attention(untouched),
            "a new chat whose opening has never been sent has asked no agent for an answer"
        );
        for settled in [
            ChatAttentionState {
                archived: true,
                ..waiting
            },
            ChatAttentionState {
                deleting: true,
                ..waiting
            },
            ChatAttentionState {
                working: true,
                ..waiting
            },
            ChatAttentionState {
                dispatching: true,
                ..waiting
            },
            ChatAttentionState {
                answering: true,
                ..waiting
            },
            ChatAttentionState {
                merge: Some(ChatMergeIndicator::Queued),
                ..waiting
            },
            ChatAttentionState {
                merge: Some(ChatMergeIndicator::Merged),
                ..waiting
            },
            ChatAttentionState {
                merge: Some(ChatMergeIndicator::Active),
                ..waiting
            },
            ChatAttentionState {
                merge: Some(ChatMergeIndicator::Canon),
                ..waiting
            },
            ChatAttentionState {
                merging_automatically: true,
                ..waiting
            },
            ChatAttentionState {
                repairing_unattended: true,
                ..waiting
            },
            ChatAttentionState {
                excused: true,
                ..waiting
            },
        ] {
            assert!(
                !chat_wants_attention(settled),
                "each condition alone settles a chat: {settled:?}"
            );
        }
        let pending = ChatAttentionState {
            group: None,
            archived: true,
            deleting: true,
            pending_confirmation: true,
            pending_question: false,
            handed_off: false,
            started: false,
            working: true,
            dispatching: true,
            answering: true,
            excused: false,
            merge: Some(ChatMergeIndicator::Canon),
            merging_automatically: true,
            repairing_unattended: true,
            coordinated: true,
            chat: None,
            started_by: None,
            settling: false,
        };
        assert!(
            chat_wants_attention(pending),
            "an unanswered trusted card outranks lifecycle, running, reply-draft, merge, \
             unattended repair and coordinator status"
        );

        let chats = [
            ChatAttentionState {
                working: true,
                ..waiting
            },
            untouched,
            waiting,
            ChatAttentionState {
                archived: true,
                ..waiting
            },
            ChatAttentionState {
                merge: Some(ChatMergeIndicator::Queued),
                ..waiting
            },
            ChatAttentionState {
                deleting: true,
                ..waiting
            },
            ChatAttentionState {
                merge: Some(ChatMergeIndicator::Canon),
                ..waiting
            },
            waiting,
        ];
        assert_eq!(
            chats_wanting_attention(chats.into_iter()),
            vec![2, 7],
            "and the walk keeps the sidebar's own order over the chats that survive"
        );
        assert!(
            chats_wanting_attention(std::iter::empty()).is_empty(),
            "a window with no chats has nothing waiting"
        );
        assert_eq!(
            chats_wanting_attention([waiting, pending, waiting].into_iter()),
            vec![1, 0, 2],
            "pending confirmations are visited before ordinary idle chats"
        );
    }

    #[test]
    fn a_fan_out_calls_its_human_only_after_every_working_chat_finishes() {
        let finished = ChatAttentionState {
            group: Some(0x51),
            ..WAITING_CHAT
        };
        for moving in [
            ChatAttentionState {
                working: true,
                ..finished
            },
            ChatAttentionState {
                dispatching: true,
                ..finished
            },
            ChatAttentionState {
                working: true,
                excused: true,
                ..finished
            },
        ] {
            assert!(chat_wants_attention(finished));
            assert!(
                !chats_need_attention([finished, moving].into_iter()),
                "a completed fan-out member stays quiet while this linked state moves: {moving:?}"
            );
            assert!(
                chats_wanting_attention([finished, moving].into_iter()).is_empty(),
                "the sign's walk must stay as quiet as the sign"
            );
            assert_eq!(
                attention_level([finished, moving].into_iter()),
                AttentionLevel::Quiet,
                "the attention feed must not announce one early fan-out result"
            );

            let unrelated = WAITING_CHAT;
            assert!(
                chats_need_attention([finished, moving, unrelated].into_iter()),
                "a different chat is not linked to the fan-out and still calls its human"
            );
            assert_eq!(
                chats_wanting_attention([finished, moving, unrelated].into_iter()),
                vec![2],
                "the unfinished fan-out is withheld without swallowing unrelated attention"
            );
            assert_eq!(
                attention_level([finished, moving, unrelated].into_iter()),
                AttentionLevel::Some,
                "the unrelated result waits while some work is still moving"
            );
        }

        let finished_peer = ChatAttentionState {
            group: finished.group,
            ..WAITING_CHAT
        };
        assert!(chats_need_attention([finished, finished_peer].into_iter()));
        assert_eq!(
            chats_wanting_attention([finished, finished_peer].into_iter()),
            vec![0, 1],
            "once every fan-out member is done, all of its results join the walk together"
        );
        assert_eq!(
            attention_level([finished, finished_peer].into_iter()),
            AttentionLevel::All
        );
    }

    #[test]
    fn archived_and_different_groups_do_not_hold_a_finished_fan_out_open() {
        let finished = ChatAttentionState {
            group: Some(0x61),
            ..WAITING_CHAT
        };
        let archived_running = ChatAttentionState {
            archived: true,
            working: true,
            ..finished
        };
        assert_eq!(
            chats_wanting_attention([finished, archived_running].into_iter()),
            vec![0],
            "an archived member has left the fan-out's attention barrier"
        );
        assert_eq!(
            attention_level([finished, archived_running].into_iter()),
            AttentionLevel::All,
            "only the linked non-archived result remains in the summary's count"
        );

        let other_group_running = ChatAttentionState {
            group: Some(0x62),
            working: true,
            ..WAITING_CHAT
        };
        assert_eq!(
            chats_wanting_attention([finished, other_group_running].into_iter()),
            vec![0],
            "work in another fan-out cannot suppress this fan-out's completed result"
        );
    }

    /// Guards that `excused` silences everything—including unanswered cards—for a coordinated chat,
    /// because a partial excuse that still rings on cards would not be relied on.
    #[test]
    fn a_coordinated_chat_calls_its_person_only_for_what_waits_for_them() {
        let child = ChatAttentionState {
            coordinated: true,
            chat: None,
            started_by: None,
            ..crate::tests_prelude::WAITING_CHAT
        };
        assert!(!chat_wants_attention(child) && !chat_could_want_attention(child));
        let handed_off = ChatAttentionState {
            started: false,
            handed_off: true,
            ..child
        };
        assert!(
            !chat_wants_attention(handed_off),
            "an opening its coordinator wrote is the window's to send, not the person's"
        );
        let working = ChatAttentionState {
            working: true,
            ..child
        };
        assert!(
            !chat_moves_without_attention(working),
            "its work is not the desk's own"
        );
        for asking in [
            ChatAttentionState {
                pending_question: true,
                ..child
            },
            ChatAttentionState {
                pending_confirmation: true,
                working: true,
                ..child
            },
        ] {
            assert!(chat_wants_attention(asking), "{asking:?}");
            assert!(chats_need_attention([asking].into_iter()));
        }
        assert!(
            !chat_wants_attention(ChatAttentionState {
                pending_question: true,
                excused: true,
                ..child
            }),
            "an excuse still quiets it"
        );
    }

    /// The chats of a coordinator tree as the sign reads them: ROOT (1)
    /// started MIDDLE (2), which started LEAF (3).
    fn tree_states() -> [ChatAttentionState; 3] {
        let root = ChatAttentionState {
            chat: Some(1),
            ..crate::tests_prelude::WAITING_CHAT
        };
        let middle = ChatAttentionState {
            chat: Some(2),
            started_by: Some(1),
            coordinated: true,
            ..root
        };
        let leaf = ChatAttentionState {
            chat: Some(3),
            started_by: Some(2),
            ..middle
        };
        [root, middle, leaf]
    }

    #[test]
    fn a_coordinator_waits_for_the_chats_working_anywhere_below_it() {
        let [root, middle, leaf] = tree_states();
        assert_eq!(
            chats_wanting_attention([root, middle, leaf].into_iter()),
            [0]
        );
        let working = ChatAttentionState {
            working: true,
            ..leaf
        };
        let states = [root, middle, working];
        assert!(chats_wanting_attention(states.into_iter()).is_empty());
        assert!(!chats_need_attention(states.into_iter()));
        assert_eq!(attention_level(states.into_iter()), AttentionLevel::Quiet);
        let dispatching = ChatAttentionState {
            dispatching: true,
            ..leaf
        };
        assert!(!chats_need_attention(
            [root, middle, dispatching].into_iter()
        ));
        let asking = ChatAttentionState {
            pending_question: true,
            ..root
        };
        assert_eq!(
            chats_wanting_attention([asking, middle, working].into_iter()),
            [0]
        );
        let ringed = [
            ChatAttentionState {
                started_by: Some(3),
                coordinated: true,
                ..root
            },
            middle,
            working,
        ];
        assert!(
            chats_wanting_attention(ringed.into_iter()).is_empty(),
            "records naming each other in a ring end the walk"
        );
        // A middle chat the person took over is quiet while its own child
        // works, but holds nothing above it quiet.
        let taken = ChatAttentionState {
            coordinated: false,
            ..middle
        };
        assert_eq!(
            chats_wanting_attention([root, taken, working].into_iter()),
            [0]
        );
    }

    #[test]
    fn an_excused_chat_is_left_out_of_the_sign_and_of_the_walk_it_leads() {
        let waiting = ChatAttentionState {
            group: None,
            archived: false,
            deleting: false,
            pending_confirmation: false,
            pending_question: false,
            handed_off: false,
            started: true,
            working: false,
            dispatching: false,
            answering: false,
            excused: false,
            merge: None,
            merging_automatically: false,
            repairing_unattended: false,
            coordinated: false,
            chat: None,
            started_by: None,
            settling: false,
        };
        let excused = ChatAttentionState {
            excused: true,
            ..waiting
        };
        assert!(
            chat_wants_attention(waiting) && !chat_wants_attention(excused),
            "one press takes a chat the sign was standing for out of it"
        );
        let carded = ChatAttentionState {
            pending_confirmation: true,
            working: true,
            ..waiting
        };
        assert!(
            chat_wants_attention(carded),
            "an unanswered trusted card is what the sign is loudest about"
        );
        assert!(
            !chat_wants_attention(ChatAttentionState {
                excused: true,
                ..carded
            }),
            "and an excuse outranks even that, because the reader set it knowing"
        );
        assert_eq!(
            chats_wanting_attention(
                [
                    ChatAttentionState {
                        excused: true,
                        ..carded
                    },
                    excused,
                    waiting,
                    carded,
                ]
                .into_iter()
            ),
            vec![3, 2],
            "the walk visits exactly the chats the sign counted, cards first"
        );
        assert!(
            chats_wanting_attention([excused].into_iter()).is_empty(),
            "and a window whose every chat is excused offers no sign to press"
        );
    }

    #[test]
    fn the_summary_is_quiet_while_the_title_bar_carries_no_sign() {
        assert_eq!(
            attention_level(std::iter::empty()),
            AttentionLevel::Quiet,
            "a window with no chats at all has nothing to report"
        );
        let working = ChatAttentionState {
            working: true,
            ..WAITING_CHAT
        };
        assert_eq!(
            attention_level([working].into_iter()),
            AttentionLevel::Quiet,
            "a chat still getting on with something is not the sign, so it is not the attention summary"
        );
        assert_ne!(
            attention_level([working].into_iter()),
            attention_level([WAITING_CHAT].into_iter()),
            "and the attention summary says something different the moment that chat stops"
        );
    }

    #[test]
    fn the_summary_is_partial_while_anything_is_still_moving() {
        assert_eq!(
            attention_level(
                [
                    WAITING_CHAT,
                    ChatAttentionState {
                        working: true,
                        ..WAITING_CHAT
                    },
                ]
                .into_iter()
            ),
            AttentionLevel::Some,
            "one chat waiting is the sign, but a chat still running will move by itself"
        );
    }

    #[test]
    fn an_accepted_change_marker_does_not_hide_new_work_from_the_summary() {
        for merge in [
            ChatMergeIndicator::Conflict,
            ChatMergeIndicator::Queued,
            ChatMergeIndicator::Merged,
            ChatMergeIndicator::Active,
            ChatMergeIndicator::Canon,
        ] {
            let settled = ChatAttentionState {
                merge: Some(merge),
                ..WAITING_CHAT
            };
            assert!(
                !chat_is_attention_eligible(settled),
                "an idle {merge:?} chat stays outside the attention count"
            );
            for moving in [
                ChatAttentionState {
                    working: true,
                    ..settled
                },
                ChatAttentionState {
                    dispatching: true,
                    ..settled
                },
            ] {
                assert!(
                    chat_is_attention_eligible(moving),
                    "new automatic work makes a {merge:?} chat eligible again"
                );
                assert_eq!(
                    attention_level([WAITING_CHAT, moving].into_iter()),
                    AttentionLevel::Some,
                    "the attention summary must remain partial while a {merge:?} chat moves"
                );
            }
        }
    }

    /// Auto-merging is counted like `Queued` in the attention summary: idle neither requests
    /// attention nor blocks a peer from all-waiting, while new work in it counts as active work.
    #[test]
    fn a_chat_merging_itself_is_counted_as_queued() {
        let merging = ChatAttentionState {
            merging_automatically: true,
            ..WAITING_CHAT
        };
        let queued = ChatAttentionState {
            merge: Some(ChatMergeIndicator::Queued),
            ..WAITING_CHAT
        };
        assert!(!chat_is_attention_eligible(merging));
        assert_eq!(
            attention_level([merging].into_iter()),
            AttentionLevel::Quiet,
            "a chat merging itself requests no attention"
        );
        assert_eq!(
            attention_level([WAITING_CHAT, merging].into_iter()),
            attention_level([WAITING_CHAT, queued].into_iter()),
        );
        assert_eq!(
            attention_level([WAITING_CHAT, merging].into_iter()),
            AttentionLevel::All,
        );
        let moving = ChatAttentionState {
            working: true,
            ..merging
        };
        assert!(chat_is_attention_eligible(moving));
        assert_eq!(
            attention_level([WAITING_CHAT, moving].into_iter()),
            AttentionLevel::Some,
            "new work in a chat merging itself keeps the summary below all-waiting"
        );
        assert!(
            chat_wants_attention(ChatAttentionState {
                pending_question: true,
                ..merging
            }),
            "a question still calls its person"
        );
    }

    /// Unattended repair chats are idle between Mutator steps and excluded from
    /// attention/all-waiting blocking like manager-carried chats, while active repair work still
    /// counts and cards/questions still alert.
    #[test]
    fn an_unattended_repair_chat_is_counted_as_carried() {
        let repairing = ChatAttentionState {
            repairing_unattended: true,
            ..WAITING_CHAT
        };
        assert!(!chat_wants_attention(repairing));
        assert!(!chat_is_attention_eligible(repairing));
        assert_eq!(
            attention_level([repairing].into_iter()),
            AttentionLevel::Quiet,
            "an idle repair chat nobody wrote into requests no attention"
        );
        assert_eq!(
            attention_level([WAITING_CHAT, repairing].into_iter()),
            AttentionLevel::All,
        );
        let moving = ChatAttentionState {
            working: true,
            ..repairing
        };
        assert!(chat_is_attention_eligible(moving));
        assert_eq!(
            attention_level([WAITING_CHAT, moving].into_iter()),
            AttentionLevel::Some,
            "a repair agent at work keeps the summary below all-waiting"
        );
        for calling in [
            ChatAttentionState {
                pending_question: true,
                ..repairing
            },
            ChatAttentionState {
                pending_confirmation: true,
                ..repairing
            },
        ] {
            assert!(
                chat_wants_attention(calling),
                "a question or a trusted card still calls its person: {calling:?}"
            );
        }
    }

    #[test]
    fn a_silence_runs_out_by_itself_and_a_moved_clock_ends_it_early() {
        const NOW: u64 = 1_780_000_000_000;
        assert!(
            attention_silence_stands(NOW + ATTENTION_SILENCE_MILLIS, NOW),
            "the silence a press just asked for stands for the whole of it"
        );
        assert!(attention_silence_stands(NOW + 1, NOW));
        assert!(
            !attention_silence_stands(NOW, NOW),
            "and is over at the moment it names, without anyone writing that down"
        );
        assert!(!attention_silence_stands(NOW - 1, NOW));
        assert!(
            !attention_silence_stands(NOW + ATTENTION_SILENCE_MILLIS + 1, NOW),
            "a moment further off than a silence can reach is a clock that moved under the \
             shared file, and attention is announced again"
        );
        assert!(!attention_silence_stands(u64::MAX, 0));
    }

    #[test]
    fn the_secondary_press_cycles_enabled_five_minutes_and_until_enabled() {
        const NOW: u64 = 1_780_000_000_000;
        let paused = AttentionSilence::Enabled.next(NOW);
        assert_eq!(
            paused,
            AttentionSilence::Temporary(NOW + ATTENTION_SILENCE_MILLIS)
        );
        assert_eq!(paused.current(NOW + ATTENTION_SILENCE_MILLIS - 1), paused);
        assert_eq!(
            paused.current(NOW + ATTENTION_SILENCE_MILLIS),
            AttentionSilence::Enabled
        );
        let disabled = paused.next(NOW);
        assert_eq!(disabled, AttentionSilence::UntilEnabled);
        for now in [0, NOW, NOW + ATTENTION_SILENCE_MILLIS, u64::MAX] {
            assert_eq!(disabled.current(now), AttentionSilence::UntilEnabled);
        }
        assert_eq!(disabled.next(NOW), AttentionSilence::Enabled);
        assert_eq!(
            paused.next(NOW + ATTENTION_SILENCE_MILLIS),
            AttentionSilence::Temporary(NOW + 2 * ATTENTION_SILENCE_MILLIS),
            "an expired silence is enabled, so the next press starts a new one"
        );
    }

    #[test]
    fn a_silence_crosses_the_sign_out_and_keeps_its_switch_standing() {
        let working = ChatAttentionState {
            working: true,
            ..WAITING_CHAT
        };
        let paused = AttentionSilence::Temporary(1);
        let off = AttentionSilence::UntilEnabled;
        for (states, silence, sign) in [
            (
                vec![WAITING_CHAT],
                AttentionSilence::Enabled,
                AttentionSign::Waiting,
            ),
            (vec![WAITING_CHAT], paused, AttentionSign::WaitingSilenced),
            (vec![WAITING_CHAT], off, AttentionSign::WaitingDisabled),
            (
                vec![working],
                AttentionSilence::Enabled,
                AttentionSign::Quiet,
            ),
            (vec![working], paused, AttentionSign::Silenced),
            (vec![], off, AttentionSign::Disabled),
        ] {
            assert_eq!(
                attention_sign_shown(states.into_iter(), silence),
                Some(sign)
            );
        }
        for sign in [
            AttentionSign::Waiting,
            AttentionSign::WaitingSilenced,
            AttentionSign::WaitingDisabled,
        ] {
            assert!(sign.walks_waiting_chats(), "{sign:?} leads to its chats");
        }
        for sign in [
            AttentionSign::Quiet,
            AttentionSign::Silenced,
            AttentionSign::Disabled,
        ] {
            assert!(
                !sign.walks_waiting_chats(),
                "{sign:?} has no chat behind it"
            );
        }
        assert!(!AttentionSign::Waiting.silenced() && !AttentionSign::Quiet.silenced());
        assert!(
            AttentionSign::WaitingSilenced.silenced()
                && !AttentionSign::WaitingSilenced.disabled_until_enabled()
        );
        assert!(
            AttentionSign::Disabled.silenced() && AttentionSign::Disabled.disabled_until_enabled()
        );
    }

    #[test]
    fn a_silenced_sign_tells_subscribers_that_nothing_waits() {
        let states = [
            WAITING_CHAT,
            ChatAttentionState {
                working: true,
                ..WAITING_CHAT
            },
        ];
        let announced = attention_snapshot_published(states.into_iter(), AttentionSilence::Enabled);
        assert_eq!(announced, attention_snapshot(states.into_iter()));
        assert_eq!((announced.waiting, announced.eligible), (1, 2));
        for silence in [
            AttentionSilence::Temporary(1),
            AttentionSilence::UntilEnabled,
        ] {
            let silenced = attention_snapshot_published(states.into_iter(), silence);
            assert_eq!(
                (silenced.waiting, silenced.eligible),
                (0, 2),
                "{silence:?} reports all is well while work still counts"
            );
        }
    }

    #[test]
    fn the_summary_is_all_waiting_once_every_eligible_chat_waits() {
        assert_eq!(
            attention_level([WAITING_CHAT, WAITING_CHAT].into_iter()),
            AttentionLevel::All,
            "nothing is left running, so nothing moves until their human comes back"
        );
    }

    #[test]
    fn a_chat_the_sign_ignores_never_prevents_the_all_waiting_state() {
        let settled = [
            ChatAttentionState {
                archived: true,
                ..WAITING_CHAT
            },
            ChatAttentionState {
                deleting: true,
                ..WAITING_CHAT
            },
            ChatAttentionState {
                excused: true,
                ..WAITING_CHAT
            },
            ChatAttentionState {
                started: false,
                ..WAITING_CHAT
            },
            ChatAttentionState {
                merge: Some(ChatMergeIndicator::Queued),
                ..WAITING_CHAT
            },
            ChatAttentionState {
                merge: Some(ChatMergeIndicator::Merged),
                ..WAITING_CHAT
            },
            ChatAttentionState {
                merge: Some(ChatMergeIndicator::Active),
                ..WAITING_CHAT
            },
            ChatAttentionState {
                merge: Some(ChatMergeIndicator::Canon),
                ..WAITING_CHAT
            },
        ];
        for ignored in settled {
            assert!(
                !chat_could_want_attention(ignored),
                "a chat the sign never counts is not one the attention summary measures against"
            );
            assert_eq!(
                attention_level([WAITING_CHAT, ignored].into_iter()),
                AttentionLevel::All,
                "every eligible chat is asking, whatever else is listed beside them"
            );
            assert_eq!(
                attention_level([ignored].into_iter()),
                AttentionLevel::Quiet,
                "and on its own it is no sign at all, so the attention summary stays out rather than \
                 counting nothing as everything"
            );
        }
    }

    #[test]
    fn an_unanswered_card_counts_wherever_the_chat_stands() {
        // Guards that an unanswered trusted card counts in both the sign and attention summary even
        // when the chat is archived, working, and already `Canon`.
        let carded = ChatAttentionState {
            archived: true,
            working: true,
            merge: Some(ChatMergeIndicator::Canon),
            pending_confirmation: true,
            ..WAITING_CHAT
        };
        assert!(chat_wants_attention(carded));
        assert!(
            chat_could_want_attention(carded),
            "a chat the sign stands for is one the attention summary's all-waiting state is measured against"
        );
        assert_eq!(attention_level([carded].into_iter()), AttentionLevel::All);
        assert_eq!(
            attention_level(
                [
                    carded,
                    ChatAttentionState {
                        working: true,
                        ..WAITING_CHAT
                    },
                ]
                .into_iter()
            ),
            AttentionLevel::Some,
            "beside a chat that is still running it is one waiting chat among others"
        );
    }

    #[test]
    fn the_attention_walk_includes_waiting_chats_before_a_pending_card() {
        for pending in [
            ChatAttentionState {
                pending_confirmation: true,
                ..WAITING_CHAT
            },
            ChatAttentionState {
                pending_question: true,
                ..WAITING_CHAT
            },
        ] {
            let waiting =
                chats_wanting_attention([WAITING_CHAT, pending, WAITING_CHAT].into_iter());
            assert_eq!(waiting, vec![1, 0, 2]);
            let mut active = None;
            let walk = (0..7)
                .map(|_| {
                    active = next_attention_chat(&waiting, active);
                    active.unwrap()
                })
                .collect::<Vec<_>>();
            assert_eq!(walk, vec![1, 0, 2, 1, 0, 2, 1]);
            assert_eq!(next_attention_chat(&waiting, Some(3)), Some(1));
        }
    }

    #[test]
    fn pressing_the_attention_sign_again_walks_every_waiting_chat_and_starts_over() {
        let waiting = [1, 4, 5];
        assert_eq!(
            next_attention_chat(&waiting, None),
            Some(1),
            "with no chat open the walk starts at the first waiting one"
        );
        assert_eq!(next_attention_chat(&waiting, Some(1)), Some(4));
        assert_eq!(next_attention_chat(&waiting, Some(4)), Some(5));
        assert_eq!(
            next_attention_chat(&waiting, Some(5)),
            Some(1),
            "the press after the last waiting chat starts the walk over"
        );
        assert_eq!(
            next_attention_chat(&waiting, Some(2)),
            Some(4),
            "a chat that is working anchors the walk at its own place in the list"
        );
        assert_eq!(
            next_attention_chat(&waiting, Some(9)),
            Some(1),
            "and so does one standing after every waiting chat"
        );
        assert_eq!(
            next_attention_chat(&[3], Some(3)),
            Some(3),
            "one waiting chat is walked to again however often it is asked for"
        );
        assert_eq!(
            next_attention_chat(&[], Some(0)),
            None,
            "nothing waiting is nothing to open, which is also when no sign stands"
        );
    }
    #[test]
    fn a_trusted_card_calls_for_attention_while_its_fanout_peer_works() {
        for dispatching in [false, true] {
            let peer = ChatAttentionState {
                group: Some(17),
                working: !dispatching,
                dispatching,
                ..WAITING_CHAT
            };
            let card = ChatAttentionState {
                group: Some(17),
                pending_confirmation: true,
                working: true,
                ..WAITING_CHAT
            };
            let settled = ChatAttentionState {
                group: Some(17),
                ..WAITING_CHAT
            };
            let states = [peer, settled, card];
            assert!(chats_need_attention(states.into_iter()));
            assert_eq!(chats_wanting_attention(states.into_iter()), [2]);
        }
    }

    /// Guards against transient waiting flickers when two state sources catch up to one operation
    /// at different times: fleeting waiting never hits the sign/walk/subscribers, and any break
    /// restarts `ATTENTION_SETTLE`.
    #[test]
    fn only_a_chat_that_stays_waiting_calls_its_person() {
        let start = seeddesk_core::clock::behaviour();
        let waiting = ChatAttentionState {
            chat: Some(7),
            ..WAITING_CHAT
        };
        let working = ChatAttentionState {
            working: true,
            ..waiting
        };
        let mut settling = AttentionSettling::default();
        let counted = |settling: &AttentionSettling, state, now| {
            let mut states = [state];
            settling.apply(&mut states, now);
            (
                chats_need_attention(states.into_iter()),
                chats_wanting_attention(states.into_iter()),
                attention_snapshot(states.into_iter()),
            )
        };

        assert!(!settling.observe([waiting].into_iter(), start));
        assert_eq!(settling.deadline(start), Some(start + ATTENTION_SETTLE));
        let moment = start + Duration::from_secs(1);
        let (sign, walk, snapshot) = counted(&settling, waiting, moment);
        assert!(!sign && walk.is_empty());
        assert_eq!((snapshot.waiting, snapshot.eligible), (0, 1));
        assert!(!settling.observe([working].into_iter(), moment));
        assert_eq!(settling.deadline(moment), None);

        let again = start + Duration::from_secs(2);
        assert!(!settling.observe([waiting].into_iter(), again));
        let before = again + ATTENTION_SETTLE - Duration::from_millis(1);
        assert!(!settling.observe([waiting].into_iter(), before));
        assert!(!counted(&settling, waiting, before).0);
        assert_eq!(settling.deadline(before), Some(again + ATTENTION_SETTLE));

        let due = again + ATTENTION_SETTLE;
        assert!(settling.observe([waiting].into_iter(), due));
        let (sign, walk, snapshot) = counted(&settling, waiting, due);
        assert!(sign);
        assert_eq!(walk, [0]);
        assert_eq!((snapshot.waiting, snapshot.eligible), (1, 1));
        assert_eq!(settling.deadline(due), None);

        assert!(settling.observe([working].into_iter(), due));
        assert!(!counted(&settling, working, due).0);
    }

    /// A chat still settling holds its fan-out and its coordinator tree as a
    /// waiting chat does: it neither calls its person early nor lets the
    /// group's other finished members call theirs.
    #[test]
    fn a_settling_chat_leaves_its_group_as_it_was() {
        let first = ChatAttentionState {
            group: Some(1),
            chat: Some(1),
            ..WAITING_CHAT
        };
        let second = ChatAttentionState {
            chat: Some(2),
            settling: true,
            ..first
        };
        assert_eq!(chats_wanting_attention([first, second].into_iter()), [0]);
        let snapshot = attention_snapshot([first, second].into_iter());
        assert_eq!((snapshot.waiting, snapshot.eligible), (1, 2));
    }
}
