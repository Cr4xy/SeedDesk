//! Renders each view whole and damage-restricted to compare pixel-for-pixel; any region omitted
//! from the frame plan shows up immediately as a stale pixel instead of failing silently.

use super::*;
use crate::frontend::headless::HeadlessMutator;
use crate::frontend::polling::THINKING_WHOLE_FRAME;
use crate::frontend::tests::render_performance::{synthetic_chats, synthetic_mutator_view};

/// A window small enough to render many times in a debug build and still
/// large enough to lay out a sidebar, a header and a conversation.
const WIDTH: u32 = 900;
const HEIGHT: u32 = 640;

struct Frame {
    font: Font,
    layout: MutatorFrameLayout,
    scale: f32,
}

impl Frame {
    fn new(scale: f32) -> Self {
        Self {
            font: test_font(),
            layout: mutator_frame_layout(WIDTH, HEIGHT, scale).unwrap(),
            scale,
        }
    }

    fn plan(&self, view: &MutatorView) -> FramePlan {
        let mut plan = FramePlan::default();
        let mut canvas =
            Canvas::planning(self.layout.width, self.layout.height, self.scale, &mut plan);
        render_mutator(&mut canvas, WIDTH, HEIGHT, &self.font, view);
        plan
    }

    fn whole(&self, view: &MutatorView) -> Vec<u8> {
        let mut pixels = vec![0_u8; self.layout.bytes];
        let mut canvas = Canvas::over(
            &mut pixels,
            self.layout.width,
            self.layout.height,
            self.scale,
        );
        render_mutator(&mut canvas, WIDTH, HEIGHT, &self.font, view);
        pixels
    }

    fn step(&self, what: &str, before: &MutatorView, after: &MutatorView) -> Damage {
        let planned_before = self.plan(before);
        let planned_after = self.plan(after);
        let damage = planned_after
            .damage_since(&planned_before)
            .expect("both frames are planned at this window's exact size");
        let mut repainted = self.whole(before);
        let diverged = {
            let mut canvas = Canvas::repainting(
                &mut repainted,
                self.layout.width,
                self.layout.height,
                self.scale,
                &planned_after,
                damage,
            );
            render_mutator(&mut canvas, WIDTH, HEIGHT, &self.font, after);
            canvas.diverged()
        };
        assert!(
            !diverged,
            "{what} at scale {}: the paint made calls the plan did not",
            self.scale
        );
        let expected = self.whole(after);
        if let Some(index) = repainted
            .iter()
            .zip(&expected)
            .position(|(drawn, expected)| drawn != expected)
        {
            let pixel = index / 4;
            let (x, y) = (
                pixel as i32 % self.layout.width,
                pixel as i32 / self.layout.width,
            );
            // Find which planned draws claimed the mismatched pixel: an unclaimed pixel means a
            // draw call's reported bounds are smaller than what it rasterized, leaving stale pixels
            // behind.
            let claimants: Vec<_> = planned_after
                .draws()
                .iter()
                .enumerate()
                .filter(|(_, draw)| draw.bounds.contains(x, y))
                .map(|(order, draw)| (order, draw.bounds, damage.intersects(draw.bounds)))
                .collect();
            panic!(
                "{what} at scale {}: device pixel ({x}, {y}) is {} where a whole redraw \
                 draws {}. The frame repainted {:?}, and the calls claiming that pixel, \
                 with whether each was painted, were {claimants:?}",
                self.scale,
                repainted[index],
                expected[index],
                damage.rects(),
            );
        }
        damage
    }
}

/// How many device pixels a set of regions covers, at most: overlapping
/// regions are counted twice, which only makes this a weaker claim.
fn damaged_pixels(damage: Damage) -> i64 {
    damage
        .rects()
        .iter()
        .map(|rect| i64::from(rect.width()) * i64::from(rect.height()))
        .sum()
}

#[test]
fn a_repaint_matches_a_whole_redraw_through_every_kind_of_change() {
    let (_directory, store) = test_chat_store();
    // Both an integral and a fractional render scale: the regions are device
    // pixels, and a fractional scale is where a rounded edge or a glyph most
    // easily lands outside the box its drawing call claimed.
    for scale in [1.0, 1.75] {
        let frame = Frame::new(scale);
        let chats = synthetic_chats(&store, 6);
        let mut streamed = synthetic_chats(&store, 6);
        streamed[0]
            .chat
            .messages
            .last_mut()
            .unwrap()
            .text
            .push_str("one more streamed word");
        let settings = SettingsPanel::default();
        let manager = MergeManagerModel::default();
        let merges = BTreeSet::new();
        fn base<'a>(
            chats: &'a [ChatEntry],
            settings: &'a SettingsPanel,
            manager: &'a MergeManagerModel,
            merges: &'a BTreeSet<String>,
        ) -> MutatorView<'a> {
            synthetic_mutator_view(chats, settings, manager, merges)
        }
        let base = |chats| base(chats, &settings, &manager, &merges);

        let resting = base(&chats);

        let mut caret = base(&chats);
        caret.caret_visible = true;
        frame.step("a blinking caret", &resting, &caret);
        frame.step("a caret going out again", &caret, &resting);

        let mut hovered = base(&chats);
        hovered.hovered_chat = Some(2);
        frame.step("a hovered chat row", &resting, &hovered);

        let mut thinking = base(&chats);
        thinking.thinking_step = Some(3);
        let mut hopped = base(&chats);
        hopped.thinking_step = Some(4);
        frame.step("an agent starting to think", &resting, &thinking);
        frame.step("the thinking dots hopping", &thinking, &hopped);

        let mut notice = base(&chats);
        notice.notice = Some("A banner the window did not have a moment ago.");
        frame.step("a banner arriving", &resting, &notice);
        frame.step("a banner going away", &notice, &resting);

        let mut controls = base(&chats);
        controls.hovered_window_control = Some(WindowControl::Close);
        frame.step("a hovered window control", &resting, &controls);

        let mut maximized = base(&chats);
        maximized.maximized = true;
        frame.step("the window being maximized", &resting, &maximized);

        let mut archive = base(&chats);
        archive.archive_open = true;
        frame.step("the archive opening", &resting, &archive);

        let mut settings_open = base(&chats);
        settings_open.settings_open = true;
        frame.step("the settings panel opening", &resting, &settings_open);

        let mut manager_open = base(&chats);
        manager_open.manager_open = true;
        frame.step("the merge manager opening", &resting, &manager_open);

        let mut narrower = base(&chats);
        narrower.sidebar_width = DEFAULT_SIDEBAR_WIDTH - 40;
        frame.step("the sidebar being dragged narrower", &resting, &narrower);

        let mut selected = base(&chats);
        selected.active_chat = Some(3);
        frame.step("another chat being opened", &resting, &selected);

        frame.step("a streamed word", &resting, &base(&streamed));

        let mut attention = base(&chats);
        attention.attention = Some(AttentionSign::Waiting);
        frame.step("a chat asking for its human", &resting, &attention);

        let mut paused = base(&chats);
        paused.attention = Some(AttentionSign::WaitingSilenced);
        let mut disabled = base(&chats);
        disabled.attention = Some(AttentionSign::WaitingDisabled);
        frame.step("attention silenced for five minutes", &attention, &paused);
        frame.step("attention silenced until enabled", &paused, &disabled);
        frame.step("attention enabled again", &disabled, &attention);
        let mut quiet = base(&chats);
        quiet.attention = Some(AttentionSign::Quiet);
        frame.step("all waiting chats answered", &attention, &quiet);
        paused.attention = Some(AttentionSign::Silenced);
        disabled.attention = Some(AttentionSign::Disabled);
        frame.step("a quiet sign silenced for five minutes", &quiet, &paused);
        frame.step("a quiet sign silenced until enabled", &paused, &disabled);
        frame.step("a quiet sign enabled again", &disabled, &quiet);
        // The archive question shades the whole window under its card, which
        // is the largest single thing this window can raise and put away
        // again.
        let asking = WindowQuestion::Archive(ArchiveConfirmation {
            scroll: 0,
            chats: vec![crate::ConcernedChat {
                chat: chats[0].identity().to_owned(),
                title: chats[0].chat.title(),
                concerns: vec![
                    ArchiveConcern::Working,
                    ArchiveConcern::Uncommitted,
                    ArchiveConcern::Unmerged,
                ],
                keeps_worktree: false,
            }],
        });
        let mut archiving = base(&chats);
        archiving.window_question = Some(&asking);
        frame.step("the archive question being asked", &resting, &archiving);
        frame.step("the archive question being answered", &archiving, &resting);
    }
}

/// Translucent controls alpha-composite and are not idempotent: a pixel drawn twice or shared by
/// two damage regions corrupts, so repaints across bubbles, glyphs, and corners must leave pixels
/// identical.
#[test]
fn repainting_a_window_nothing_changed_in_moves_no_pixel() {
    let (_directory, store) = test_chat_store();
    for scale in [1.0, 2.0] {
        let frame = Frame::new(scale);
        let chats = synthetic_chats(&store, 6);
        let settings = SettingsPanel::default();
        let manager = MergeManagerModel::default();
        let merges = BTreeSet::new();
        let view = synthetic_mutator_view(&chats, &settings, &manager, &merges);
        let planned = frame.plan(&view);
        let expected = frame.whole(&view);
        let (width, height) = (frame.layout.width, frame.layout.height);
        for regions in [
            vec![DeviceRect::new(0, 0, width, height)],
            vec![DeviceRect::new(width / 3, height / 4, width, height / 2)],
            vec![
                DeviceRect::new(0, 0, width / 5, height),
                DeviceRect::new(width / 2, height / 3, width / 2 + 40, height / 3 + 40),
            ],
            vec![
                DeviceRect::new(7, 11, 9, 13),
                DeviceRect::new(width - 3, height - 5, width, height),
                DeviceRect::new(width / 4, 0, width / 4 + 1, height),
            ],
        ] {
            let mut damage = Damage::none();
            for region in &regions {
                damage.add(*region);
            }
            let mut repainted = expected.clone();
            {
                let mut canvas =
                    Canvas::repainting(&mut repainted, width, height, scale, &planned, damage);
                render_mutator(&mut canvas, WIDTH, HEIGHT, &frame.font, &view);
                assert!(!canvas.diverged());
            }
            assert!(
                repainted == expected,
                "repainting {:?} at scale {scale} moved a pixel",
                damage.rects()
            );
        }
    }
}

#[test]
fn a_frame_nothing_changed_in_repaints_nothing() {
    let (_directory, store) = test_chat_store();
    let frame = Frame::new(2.0);
    let chats = synthetic_chats(&store, 4);
    let settings = SettingsPanel::default();
    let manager = MergeManagerModel::default();
    let merges = BTreeSet::new();
    let view = synthetic_mutator_view(&chats, &settings, &manager, &merges);
    let damage = frame
        .plan(&view)
        .damage_since(&frame.plan(&view))
        .expect("both frames are planned at this window's exact size");
    assert!(
        damage.is_empty(),
        "an unchanged window must cost no pixels at all, and it repainted {:?}",
        damage.rects()
    );
}

#[test]
fn a_caret_and_a_hover_cost_a_fraction_of_the_window() {
    let (_directory, store) = test_chat_store();
    let frame = Frame::new(2.0);
    let chats = synthetic_chats(&store, 6);
    let settings = SettingsPanel::default();
    let manager = MergeManagerModel::default();
    let merges = BTreeSet::new();
    let base = || synthetic_mutator_view(&chats, &settings, &manager, &merges);
    let window = i64::from(frame.layout.width) * i64::from(frame.layout.height);

    let mut caret = base();
    caret.caret_visible = true;
    let blink = damaged_pixels(frame.step("a blinking caret", &base(), &caret));
    assert!(
        blink * 200 < window,
        "a caret blink repainted {blink} of {window} device pixels"
    );

    let mut hovered = base();
    hovered.hovered_window_control = Some(WindowControl::Close);
    let hover = damaged_pixels(frame.step("a hovered window control", &base(), &hovered));
    assert!(
        hover * 100 < window,
        "a hovered title-bar control repainted {hover} of {window} device pixels"
    );

    let mut streamed = synthetic_chats(&store, 6);
    streamed[0]
        .chat
        .messages
        .last_mut()
        .unwrap()
        .text
        .push_str("one more streamed word");
    let after = synthetic_mutator_view(&streamed, &settings, &manager, &merges);
    let token = frame.step("a streamed word", &base(), &after);
    let sidebar = frame.layout.width * DEFAULT_SIDEBAR_WIDTH / i32::try_from(WIDTH).unwrap();
    assert!(
        !token
            .rects()
            .iter()
            .any(|rect| rect.left < sidebar / 2 && !rect.is_empty()),
        "a streamed token must leave the chat list alone, and it repainted {:?}",
        token.rects()
    );
}

fn working_long_conversation() -> (HeadlessMutator, usize) {
    let mut headless = HeadlessMutator::open();
    let index = headless.store_chat("0000000000000000000000000000f22a");
    headless.attach_host(index);
    headless.mutator.transition_active_chat(Some(index));
    {
        let chat = &mut headless.mutator.chats[index].chat;
        for number in 0..120 {
            chat.messages.push(ChatMessage {
                speaker: Speaker::Agent,
                text: format!("Message {number}, long enough to take a line of its own."),
                item_id: None,
                model: None,
                at_unix_ms: None,
            });
        }
        chat.invalidate_geometry();
        chat.status = ChatStatus::Streaming;
    }
    headless.mutator.animate_thinking();
    assert!(headless.mutator.thinking_step.is_some());
    headless.draw();
    (headless, index)
}

/// Long enough for the thinking indicator to reach its next step: a step is
/// a thirty-third of its cycle, which no whole number of milliseconds is.
pub(super) fn thinking_step() -> Duration {
    crate::ui::paint::THINKING_CYCLE / crate::ui::paint::THINKING_CYCLE_STEPS as u32
        + Duration::from_millis(1)
}

/// Off-screen thinking steps skip redraws until [`THINKING_WHOLE_FRAME`] elapses without a whole
/// draw; visible steps draw every tick, and stopping the indicator always redraws.
#[test]
fn thinking_steps_out_of_view_ask_only_for_the_occasional_whole_frame() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, index) = working_long_conversation();
    headless.advance(thinking_step());
    headless.mutator.animate_thinking();
    assert!(headless.mutator.frames.is_dirty(), "the dots stand in view");
    headless.draw();

    headless.mutator.chats[index].chat.scroll = TranscriptScroll::Held {
        message: 0,
        pixels: 0,
    };
    headless.mutator.frames.invalidate();
    headless.draw();
    assert_eq!(
        headless.mutator.chats[index]
            .chat
            .thinking_indicator_on_screen(),
        Some(false)
    );
    headless.advance(THINKING_WHOLE_FRAME);
    headless.mutator.animate_thinking();
    assert!(
        headless.mutator.frames.is_dirty(),
        "the window is drawn whole"
    );
    assert_eq!(headless.mutator.thinking_restep, None);
    headless.draw();
    let mut quiet = 0;
    for _ in 0..4 {
        let step = headless.mutator.thinking_step;
        headless.advance(thinking_step());
        headless.mutator.animate_thinking();
        assert_ne!(headless.mutator.thinking_step, step, "the bounce goes on");
        if !headless.mutator.frames.is_dirty() {
            quiet += 1;
        }
    }
    assert_eq!(quiet, 4, "no frame for dots out of view between whole ones");

    headless.mutator.chats[index].chat.status = ChatStatus::Ready;
    headless.mutator.animate_thinking();
    assert_eq!(headless.mutator.thinking_step, None);
    assert!(
        headless.mutator.frames.is_dirty(),
        "stopping changes the layout"
    );
}

/// A change that moved what the window shows without asking for a frame of
/// its own is still drawn within [`THINKING_WHOLE_FRAME`] while an agent
/// works: the bounce then asks for the window drawn whole rather than for its
/// dots alone, as every step once did.
#[test]
fn a_change_nobody_drew_shows_within_a_whole_frame_of_the_bounce() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, index) = working_long_conversation();
    headless.mutator.chats[index].chat.scroll = TranscriptScroll::Held {
        message: 60,
        pixels: 0,
    };
    let mut waited = Duration::ZERO;
    loop {
        headless.advance(thinking_step());
        waited += thinking_step();
        headless.mutator.animate_thinking();
        if headless.mutator.frames.is_dirty() && headless.mutator.thinking_restep.is_none() {
            break;
        }
        assert!(
            waited <= THINKING_WHOLE_FRAME + thinking_step(),
            "the bounce asked for no whole frame"
        );
        headless.draw();
    }
}

/// A thinking step asked of a window owing no other change is marked as the
/// frame's only change, so the graphics card draws it into the scene it
/// kept; any change asked for after it, or owed before it, takes that away.
#[test]
fn only_a_thinking_step_owing_nothing_else_is_drawn_into_the_kept_scene() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, _) = working_long_conversation();
    headless.advance(thinking_step());
    headless.mutator.animate_thinking();
    let revision = headless.mutator.frames.revision();
    assert_eq!(headless.mutator.thinking_restep, Some(revision));
    headless.mutator.frames.invalidate();
    assert_ne!(
        headless.mutator.thinking_restep,
        Some(headless.mutator.frames.revision())
    );
    headless.draw();

    headless.mutator.frames.invalidate();
    headless.advance(thinking_step());
    headless.mutator.animate_thinking();
    assert_eq!(headless.mutator.thinking_restep, None);

    headless.draw();
    headless.advance(THINKING_WHOLE_FRAME);
    headless.mutator.animate_thinking();
    assert_eq!(
        headless.mutator.thinking_restep, None,
        "a step owing a whole frame is not drawn into the kept scene"
    );
}
