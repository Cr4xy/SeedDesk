//! An actual streamed turn consumed and painted before its provider is
//! allowed to complete. Transport receipts alone satisfy none of the UI
//! assertions; the production frontend and its committed buffers do.

use super::hosted::{
    chat_after_a_first_turn, codex_answer, codex_turn_usd, new_codex_chat, picker_codex_model,
    projection, provider_pid, takes_decisions, texts, transcript, transcript_records,
};
use super::*;
use crate::frontend::headless::hosted::streaming::{
    wait_without_frontend, HostedTurnHold, StreamBoundary, StreamReceipt,
};
use crate::frontend::headless::hosted::{
    await_retired, capture_forest, process_birth, CapturedProcess,
};
use crate::frontend::headless::{newest_exchanged, DeskFrame, HeadlessMutator};
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

fn agent_bubble() -> Color {
    themed(|palette| palette.transcript.answer_bubble)
}
fn agent_text() -> Color {
    themed(|palette| palette.transcript.message_text)
}

#[test]
fn polling_a_stream_waits_for_complete_records_and_rejects_complete_corruption() {
    seeddesk_test_seal::seal_test!();
    let mut log = tempfile::NamedTempFile::new().unwrap();
    let user = json!({"kind": "user", "text": "Smoke"});
    writeln!(log, "{user}").unwrap();
    let delta = json!({"kind": "delta", "text": "Grüße"});
    for byte in serde_json::to_vec(&delta).unwrap() {
        log.write_all(&[byte]).unwrap();
        assert_eq!(transcript_records(log.path()), std::slice::from_ref(&user));
    }
    log.write_all(b"\n").unwrap();
    assert_eq!(transcript_records(log.path()), [user, delta]);
    log.write_all(b"{broken\n").unwrap();
    assert!(std::panic::catch_unwind(|| transcript_records(log.path())).is_err());
}

fn prepared(headless: &mut HeadlessMutator, text: &str) -> (usize, String) {
    let (index, identity) = new_codex_chat(headless);
    headless.type_text(text);
    headless.press_key(Keysym::Return, None);
    headless.settle_filesystem();
    (index, identity)
}

fn agent_replies(window: &HeadlessMutator, identity: &str) -> Vec<String> {
    projection(window, identity)
        .into_iter()
        .filter(|(speaker, _)| *speaker == Speaker::Agent)
        .map(|(_, text)| text)
        .collect()
}

fn solo_conversion_during_a_reply(keep_answering_model: bool) {
    let mut window = HeadlessMutator::open_hosted_with_providers();
    let (index, identity) = chat_after_a_first_turn(&mut window);
    let model = picker_codex_model();
    let replies_before = agent_replies(&window, &identity).len();
    window.run_until("the first turn to settle", |window| {
        takes_decisions(window, index)
    });
    window.convert_to_mixed(index);
    let log = window.mutator.chat_store.log_path(&identity);
    window.run_until_time_passes(
        "the window to read the complete conversion to mixed",
        Duration::from_millis(500),
        |window| {
            let entry = &window.mutator.chats[index];
            entry.shared.pending_host_operations.is_empty()
                && takes_decisions(window, index)
                && open_chat_log(&log).unwrap().is_some_and(|recorded| {
                    recorded.transcript_messages_total == entry.chat.transcript_messages_total
                })
        },
    );
    let mut hold = window.hosted().hold_codex_turn(&identity, 2);
    let fed = window.mutator.chats[index].chat.transcript_messages_total;
    window
        .mutator
        .request_private_chat_host(
            index,
            ChatHostWireCommand::Handover {
                text: "Keep working".to_owned(),
                model,
                fed,
            },
        )
        .unwrap();
    let accepted = hold.wait_at(&mut window, StreamBoundary::TurnAccepted);
    hold.release(&mut window, &accepted).unwrap();
    let chunk = hold.wait_at(&mut window, StreamBoundary::FirstChunk);
    let answer = codex_answer("Keep working");
    let partial_reply = |window: &HeadlessMutator| {
        newest_exchanged(&projection(window, &identity)).is_some_and(|(speaker, text)| {
            *speaker == Speaker::Agent
                && !text.is_empty()
                && text != &answer
                && answer.starts_with(text)
        }) && window.mutator.chats[index].agent_is_running()
    };
    window.run_until("the window to show the unfinished answer", |window| {
        partial_reply(window)
    });
    let provider = provider_pid(&window, &identity);
    let inputs = window.hosted().provider_inputs();
    let solo_model = if keep_answering_model {
        model
    } else {
        AgentModel::ALL
            .into_iter()
            .find(|candidate| candidate.backend() == Some(Backend::Codex) && *candidate != model)
            .expect("another Codex model")
    };

    window.mutator.convert_chat_to_solo(index, solo_model);
    window.run_until(
        "the host to answer the conversion during the reply",
        |window| {
            window.mutator.notice.is_some()
                || (!window.mutator.chats[index].chat.agent.is_mixed()
                    && window.mutator.chats[index]
                        .shared
                        .pending_host_operations
                        .is_empty()
                    // Acceptance requests a fresh host snapshot before the
                    // window can report the still-running provider again.
                    && partial_reply(window))
        },
    );
    if keep_answering_model {
        assert_eq!(window.mutator.notice, None);
        assert_eq!(
            window.mutator.chats[index].chat.agent,
            ChatAgent::chosen(model)
        );
        assert_eq!(
            window
                .mutator
                .chat_store
                .read_agent_session(&identity)
                .unwrap()
                .unwrap()
                .id,
            chunk.thread,
            "the answering model keeps its conversation"
        );
    } else {
        assert_eq!(window.mutator.notice.as_deref(), Some(TO_SOLO_HELD_NOTICE));
        assert_eq!(window.mutator.chats[index].chat.agent, ChatAgent::Mixed);
        assert!(window.mutator.chats[index]
            .shared
            .pending_host_operations
            .contains_key(&FrontendHostOperationKind::ToSolo));
    }
    assert!(partial_reply(&window));
    assert_eq!(provider_pid(&window, &identity), provider);
    assert_eq!(window.hosted().provider_inputs(), inputs);

    // The provider is still at the same held boundary after the request.
    // Let it finish before any conversion to a different model can proceed.
    hold.release(&mut window, &chunk).unwrap();
    let complete = hold.wait_at(&mut window, StreamBoundary::CompletionPending);
    hold.release(&mut window, &complete).unwrap();
    window.run_until_time_passes(
        "the original turn to finish and the conversion to settle",
        Duration::from_millis(500),
        |window| {
            newest_exchanged(&projection(window, &identity))
                == Some(&(Speaker::Agent, codex_answer("Keep working")))
                && takes_decisions(window, index)
                && window.mutator.chats[index].chat.agent == ChatAgent::chosen(solo_model)
                && window.mutator.chats[index]
                    .shared
                    .pending_host_operations
                    .is_empty()
        },
    );
    let records = transcript(&window, &identity);
    let replies = agent_replies(&window, &identity);
    assert_eq!(
        replies.len(),
        replies_before + 1,
        "conversion split the reply: {replies:?}"
    );
    assert_eq!(replies.last(), Some(&answer));
    assert_eq!(
        records
            .iter()
            .filter(|record| record["kind"] == "solo")
            .count(),
        1
    );
    if keep_answering_model {
        assert_eq!(provider_pid(&window, &identity), provider);
    }

    window.focus();
    window.type_text("Answer this alone");
    window.press_key(Keysym::Return, None);
    // Replacing the provider makes the window's host observation and
    // submission retries run on their normal timers.
    window.run_until_time_passes(
        "the solo model to answer without another handover",
        Duration::from_millis(500),
        |window| {
            newest_exchanged(&projection(window, &identity)).is_some_and(|(speaker, text)| {
                *speaker == Speaker::Agent && text.ends_with("Answer this alone.")
            }) && takes_decisions(window, index)
        },
    );
    if keep_answering_model {
        assert_eq!(provider_pid(&window, &identity), provider);
    }
    let replies = agent_replies(&window, &identity);
    assert_eq!(
        replies.len(),
        replies_before + 2,
        "the solo reply replaced earlier work: {replies:?}"
    );
    assert_eq!(replies[0], codex_answer("Smoke"));
    assert_eq!(replies[replies_before], answer);
}

/// Keeping the answering model changes where future messages go, without
/// interrupting its current turn or waiting for that turn to finish.
#[test]
fn a_mixed_chat_becomes_solo_while_its_chosen_model_is_still_answering() {
    seeddesk_test_seal::seal_test!();
    solo_conversion_during_a_reply(true);
}

/// Another model must wait until the answering model releases the worktree,
/// and the held conversion then completes without another press.
#[test]
fn a_mixed_chat_becoming_solo_on_another_model_waits_for_the_current_reply() {
    seeddesk_test_seal::seal_test!();
    solo_conversion_during_a_reply(false);
}

struct AnswerRaster {
    area: Area,
    transcript: Area,
    bubble_width: i32,
    pixels: Vec<Color>,
}

impl AnswerRaster {
    fn capture(window: &HeadlessMutator, index: usize, answer: &str) -> Self {
        let mutator = &window.mutator;
        let entry = &mutator.chats[index];
        assert_eq!(mutator.scale, 1.0, "this raster fixture is unscaled");
        let width = i32::try_from(mutator.width).unwrap();
        let layout = layout_transcript(
            &mutator.font,
            &entry.chat,
            mutator.sidebar_width,
            width,
            mutator.question_transcript_height(),
            mutator.transcript_top(),
            mutator.thinking_step.is_some(),
            chat_background_tasks_block(entry),
            mutator.field_rows(),
            mutator.scale,
        );
        let index = layout.blocks.len() - 1;
        let block = &layout.blocks[index];
        assert_eq!(block.message.speaker, Speaker::Agent);
        assert_eq!(block.message.text, answer);
        assert_eq!(block.lines.len(), 1, "the literal fixture fits one line");
        let y = layout
            .visible_blocks(layout.offset_from_end(entry.chat.scroll))
            .find_map(|(at, y)| (at == index).then_some(y))
            .expect("the answer is visible");
        // Observe the complete message-height strip, not just the expected
        // bubble width: a completed answer must not be hidden by clipping.
        // The sidebar, message labels, field and adjacent blocks lie outside.
        let area = Area {
            x: bubble_left(mutator.sidebar_width, width, block),
            y: y + BUBBLE_BLOCK_DROP,
            width: width - BUBBLE_SIDE_MARGIN - agent_bubble_left(mutator.sidebar_width),
            height: block.bubble_height,
        };
        assert!(area.y >= layout.band_top && area.y + area.height <= layout.band_bottom);
        let mut pixels = vec![0; usize::try_from(area.width * area.height * 4).unwrap()];
        let mut canvas = Canvas::over(&mut pixels, area.width, area.height, 1.0);
        fill_rect(
            &mut canvas,
            0,
            0,
            area.width,
            area.height,
            window_background_color(),
        );
        rounded_rect(
            &mut canvas,
            0,
            0,
            block.bubble_width,
            block.bubble_height,
            16,
            agent_bubble(),
        );
        // Paint the known fixture literal, independently of the message's
        // parsed runs. Compare that raster with the real committed window.
        draw_text(
            &mut canvas,
            &mutator.font,
            BUBBLE_TEXT_INSET,
            BUBBLE_TEXT_TOP + message_text_baseline(),
            answer,
            message_text_size(),
            agent_text(),
        );
        let pixels = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| Color(pixel[2], pixel[1], pixel[0]))
            .collect::<Vec<_>>();
        assert!(
            pixels.contains(&agent_text()),
            "the independent literal raster must contain visible text"
        );
        Self {
            area,
            transcript: Area {
                x: area.x,
                y: layout.band_top,
                width: area.width,
                height: layout.band_bottom - layout.band_top,
            },
            bubble_width: block.bubble_width,
            pixels,
        }
    }

    fn differences(&self, frame: &DeskFrame) -> usize {
        (0..self.area.height)
            .flat_map(|y| (0..self.area.width).map(move |x| (x, y)))
            .zip(&self.pixels)
            .filter(|((x, y), expected)| {
                frame
                    .pixel(
                        u32::try_from(self.area.x + x).unwrap(),
                        u32::try_from(self.area.y + y).unwrap(),
                    )
                    .0
                    != **expected
            })
            .count()
    }

    /// Failure-only pixels from this sealed, synthetic conversation. They
    /// travel in the ordinary retained test log because files under the
    /// seal's /tmp correctly disappear when its owner exits.
    fn evidence(
        &self,
        window: &HeadlessMutator,
        frame: &DeskFrame,
        prior_sequence: u64,
    ) -> serde_json::Value {
        let rectangle = |area: Area| [area.x, area.y, area.width, area.height];
        let entry = window
            .mutator
            .active_entry()
            .expect("the fixture chat is open");
        let last = entry.chat.messages.last();
        let pixels = (0..self.transcript.height).flat_map(|y| {
            (0..self.transcript.width).map(move |x| {
                frame
                    .pixel(
                        u32::try_from(self.transcript.x + x).unwrap(),
                        u32::try_from(self.transcript.y + y).unwrap(),
                    )
                    .0
            })
        });
        json!({
            "answer_area": rectangle(self.area),
            "transcript_area": rectangle(self.transcript),
            "bubble_width": self.bubble_width,
            "prior_frame_sequence": prior_sequence,
            "frame_sequence": frame.sequence,
            "thinking_step": window.mutator.thinking_step,
            "agent_running": entry.agent_is_running(),
            "exact_partial_running": entry.agent_is_running() && last.is_some_and(|message| {
                message.speaker == Speaker::Agent && message.text == "Hello from Codex"
            }),
            "last_message": last.map(|message| json!({
                "speaker": format!("{:?}", message.speaker), "text": message.text,
            })),
            "actual_transcript_png_base64": diagnostic_png(self.transcript, pixels),
            "expected_answer_png_base64": diagnostic_png(self.area, self.pixels.iter().copied()),
        })
    }
}

fn diagnostic_png(area: Area, pixels: impl Iterator<Item = Color>) -> String {
    assert!(area.width > 0 && area.width <= 1280 && area.height > 0 && area.height <= 800);
    let rgba = pixels
        .flat_map(|Color(red, green, blue)| [red, green, blue, 255])
        .collect::<Vec<_>>();
    let png = seeddesk_core::png::encode_rgba(
        u32::try_from(area.width).unwrap(),
        u32::try_from(area.height).unwrap(),
        &rgba,
    )
    .expect("encode the fixture's failed raster");
    if png.len() > 128 * 1024 {
        return format!("raster exceeded the diagnostic bound: {} bytes", png.len());
    }
    crate::vm_bridge::base64(&png)
}

struct PartialFrontend {
    exact_partial_running: bool,
    raster: AnswerRaster,
}

impl PartialFrontend {
    fn capture(window: &HeadlessMutator, index: usize) -> Self {
        let entry = &window.mutator.chats[index];
        Self {
            exact_partial_running: entry.agent_is_running()
                && entry.chat.messages.last().is_some_and(|message| {
                    message.speaker == Speaker::Agent && message.text == "Hello from Codex"
                }),
            raster: AnswerRaster::capture(window, index, "Hello from Codex"),
        }
    }

    fn matches(&self, frame: &DeskFrame, before: u64) -> bool {
        self.exact_partial_running && frame.sequence > before && self.raster.differences(frame) == 0
    }
}

#[test]
fn a_held_provider_turn_is_consumed_and_painted_before_explicit_completion() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open_hosted_with_providers();
    let (index, identity) = prepared(&mut window, "Smoke");
    window.draw();
    let before = window.window_frame();
    assert!(window.mutator.chats[index]
        .chat
        .messages
        .iter()
        .all(|message| message.speaker != Speaker::Agent));
    let mut hold = window.hosted().hold_codex_turn(&identity, 1);
    window.press_key(Keysym::Return, None);
    let accepted = hold.wait_at(&mut window, StreamBoundary::TurnAccepted);
    for _ in 0..3 {
        hold.check_held(&mut window, &accepted);
        assert!(texts(&transcript(&window, &identity), "delta").is_empty());
        assert!(texts(&transcript(&window, &identity), "final").is_empty());
    }
    window.draw();
    let before_delivery = window.window_frame();
    // Withhold all frontend turns while the actual provider and host work.
    // A published chunk and a recorded delta must not stand in for consumption.
    hold.release_without_frontend(&accepted).unwrap();
    let partial = hold.wait_at_without_frontend(StreamBoundary::FirstChunk);
    wait_without_frontend("the host's published first delta", || {
        texts(&transcript(&window, &identity), "delta") == ["Hello from Codex"]
    });
    assert!(window.mutator.chats[index]
        .chat
        .messages
        .iter()
        .all(|message| message.speaker != Speaker::Agent));
    assert_eq!(window.window_frame().sequence, before_delivery.sequence);
    assert_eq!(
        window
            .window_frame()
            .differing_pixels(&before_delivery, None),
        0
    );
    window.run_until(
        "the real frontend to consume the held first delta",
        |window| {
            let messages = &window.mutator.chats[index].chat.messages;
            newest_exchanged(messages).is_some_and(|message| {
                message.speaker == Speaker::Agent && message.text == "Hello from Codex"
            }) && window.mutator.chats[index].agent_is_running()
        },
    );
    // These positive round trips keep the provider live and held while the
    // observer takes additional frontend turns. No elapsed interval releases it.
    for _ in 0..3 {
        hold.check_held(&mut window, &partial);
        assert_eq!(
            texts(&transcript(&window, &identity), "delta"),
            ["Hello from Codex"]
        );
        assert!(texts(&transcript(&window, &identity), "final").is_empty());
    }
    window.draw();
    let incomplete = window.window_frame();
    let partial_state = PartialFrontend::capture(&window, index);
    assert!(
        partial_state.matches(&incomplete, before.sequence),
        "partial answer raster differs at {} pixels; hosted_stream_raster={}",
        partial_state.raster.differences(&incomplete),
        partial_state
            .raster
            .evidence(&window, &incomplete, before_delivery.sequence),
    );
    // A provider acknowledgement cannot make the stale pre-delta buffer pass.
    assert!(partial_state.raster.differences(&before) > 0);
    assert!(!partial_state.matches(&before, before.sequence));
    // Even a fresh sequence cannot make stale republished pixels pass.
    let mut republished = before_delivery.clone();
    republished.sequence = incomplete.sequence + 1;
    assert!(!partial_state.matches(&republished, before.sequence));
    assert_eq!(window.hosted().provider_inputs(), ["Smoke"]);

    hold.release(&mut window, &partial).unwrap();
    let completion = hold.wait_at(&mut window, StreamBoundary::CompletionPending);
    window.run_until(
        "the entire answer while completion is still held",
        |window| {
            newest_exchanged(&window.mutator.chats[index].chat.messages).is_some_and(|message| {
                message.speaker == Speaker::Agent && message.text == codex_answer("Smoke")
            }) && texts(&transcript(window, &identity), "delta")
                == ["Hello from Codex", ". You sent Smoke."]
        },
    );
    for _ in 0..3 {
        hold.check_held(&mut window, &completion);
        assert!(window.mutator.chats[index].agent_is_running());
        assert_eq!(window.mutator.chats[index].chat.completed_turns, 0);
        // Final only changes the journal when it changes the accumulated
        // message. This fixture's two deltas already contain the whole text.
        assert!(texts(&transcript(&window, &identity), "final").is_empty());
        assert!(window
            .mutator
            .chat_store
            .read_chat_spend(&identity)
            .loaded_or_missing()
            .codex_usd
            .is_empty());
    }
    window.draw();
    let complete_text = window.window_frame();
    let final_raster = AnswerRaster::capture(&window, index, &codex_answer("Smoke"));
    assert_eq!(final_raster.area, partial_state.raster.area);
    assert!(final_raster.bubble_width > partial_state.raster.bubble_width);
    assert_eq!(
        final_raster.differences(&complete_text),
        0,
        "the committed frame must paint the exact completed answer; hosted_stream_raster={}",
        final_raster.evidence(&window, &complete_text, incomplete.sequence),
    );
    // Keep the *same partial frontend evidence* for this substitution. The
    // final artwork must fail on its painted geometry, not on a changed model.
    assert!(partial_state.exact_partial_running);
    assert!(!partial_state.matches(&complete_text, before.sequence));
    hold.release(&mut window, &completion).unwrap();
    window.run_until(
        "the explicitly released turn to finish and be priced",
        |window| {
            window.mutator.chats[index].chat.status == ChatStatus::Ready
                && window.mutator.chats[index].chat.completed_turns == 1
                && !window
                    .mutator
                    .chat_store
                    .read_chat_spend(&identity)
                    .loaded_or_missing()
                    .codex_usd
                    .is_empty()
        },
    );
    let records = transcript(&window, &identity);
    assert_eq!(
        records
            .iter()
            .map(|record| record["kind"].as_str())
            .collect::<Vec<_>>(),
        [Some("created"), Some("user"), Some("delta"), Some("delta")]
    );
    assert_eq!(texts(&records, "user"), ["Smoke"]);
    assert_eq!(
        texts(&records, "delta"),
        ["Hello from Codex", ". You sent Smoke."]
    );
    assert!(texts(&records, "final").is_empty());
    assert_eq!(records[2]["item"], "message-1");
    assert_eq!(records[3]["item"], "message-1");
    assert_eq!(
        projection(&window, &identity),
        [
            (Speaker::User, "Smoke".into()),
            (Speaker::Agent, codex_answer("Smoke")),
        ]
    );
    assert!(
        (window
            .mutator
            .chat_store
            .read_chat_spend(&identity)
            .loaded_or_missing()
            .codex_usd[picker_codex_model().context_key()]
            - codex_turn_usd())
        .abs()
            < 1e-9
    );
    drop(hold);

    // The control is per turn, not merely the first answer's old VM fence.
    let mut later = window.hosted().hold_codex_turn(&identity, 2);
    window.type_text("Again");
    window.press_key(Keysym::Return, None);
    let second = later.wait_at(&mut window, StreamBoundary::TurnAccepted);
    assert_eq!(second.provider, accepted.provider);
    assert_eq!(second.thread, accepted.thread);
    assert_ne!(second.request_id, accepted.request_id);
    assert!(later.release(&mut window, &accepted).is_err());
    later.check_held(&mut window, &second);
    later.release(&mut window, &second).unwrap();
    let second_partial = later.wait_at(&mut window, StreamBoundary::FirstChunk);
    later.check_held(&mut window, &second_partial);
    later.release(&mut window, &second_partial).unwrap();
    let second_complete = later.wait_at(&mut window, StreamBoundary::CompletionPending);
    later.check_held(&mut window, &second_complete);
    assert_eq!(window.mutator.chats[index].chat.completed_turns, 1);
    later.release(&mut window, &second_complete).unwrap();
    window.run_until("the second exact controlled turn to finish", |window| {
        window.mutator.chats[index].chat.status == ChatStatus::Ready
            && window.mutator.chats[index].chat.completed_turns == 2
    });
    assert_eq!(window.hosted().provider_inputs(), ["Smoke", "Again"]);
    let records = transcript(&window, &identity);
    assert_eq!(
        records
            .iter()
            .map(|record| record["kind"].as_str())
            .collect::<Vec<_>>(),
        [
            Some("created"),
            Some("user"),
            Some("delta"),
            Some("delta"),
            Some("user"),
            Some("delta"),
            Some("delta")
        ]
    );
    assert_eq!(texts(&records, "user"), ["Smoke", "Again"]);
    assert_eq!(
        texts(&records, "delta"),
        [
            "Hello from Codex",
            ". You sent Smoke.",
            "Hello from Codex",
            ". You sent Again.",
        ]
    );
    assert!(texts(&records, "final").is_empty());
    assert_eq!(records[5]["item"], "message-2");
    assert_eq!(records[6]["item"], "message-2");
    assert_eq!(
        projection(&window, &identity),
        [
            (Speaker::User, "Smoke".into()),
            (Speaker::Agent, codex_answer("Smoke")),
            (Speaker::User, "Again".into()),
            (Speaker::Agent, codex_answer("Again")),
        ]
    );
}

#[test]
fn foreign_and_stale_stream_receipts_cannot_release_a_live_provider() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open_hosted_with_providers();
    let (_, identity) = prepared(&mut window, "Smoke");
    let mut hold = window.hosted().hold_codex_turn(&identity, 1);
    window.press_key(Keysym::Return, None);
    let accepted = hold.wait_at(&mut window, StreamBoundary::TurnAccepted);
    let mutations: [fn(&mut StreamReceipt); 6] = [
        |receipt| receipt.chat = "1".repeat(32),
        |receipt| receipt.owner = "2".repeat(32),
        |receipt| receipt.provider = "3".repeat(32),
        |receipt| receipt.request_id += 1,
        |receipt| receipt.turn += 1,
        |receipt| receipt.nonce = "4".repeat(32),
    ];
    for mutate in mutations {
        let mut foreign = accepted.clone();
        mutate(&mut foreign);
        assert!(hold.release(&mut window, &foreign).is_err());
        hold.check_held(&mut window, &accepted);
        assert!(texts(&transcript(&window, &identity), "delta").is_empty());
    }
    hold.release(&mut window, &accepted).unwrap();
    let partial = hold.wait_at(&mut window, StreamBoundary::FirstChunk);
    assert!(hold.release(&mut window, &accepted).is_err());
    hold.check_held(&mut window, &partial);
    assert!(texts(&transcript(&window, &identity), "final").is_empty());
    let forest = held_forest(&window, &identity);
    drop(hold);
    await_retired(&forest, "the held chat's host and provider");
}

fn namespace_births() -> BTreeSet<(u32, u64)> {
    fs::read_dir("/proc")
        .expect("complete sealed namespace inventory")
        .map(|entry| entry.expect("read a namespace inventory entry"))
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter_map(|pid| process_birth(pid).map(|birth| (pid, birth)))
        .collect()
}

/// The held chat's host and everything below it. Pidfds retain each observed
/// process incarnation through cancellation and reap, so a reused numeric PID
/// cannot make retirement pass or target a victim.
fn held_forest(window: &HeadlessMutator, identity: &str) -> Vec<CapturedProcess> {
    let host = window
        .hosted()
        .host_pid(identity)
        .expect("the held chat's host");
    let forest = capture_forest(host);
    assert!(
        forest.first().is_some_and(|process| process.pid == host),
        "the known live host disappeared or was reborn before capture"
    );
    forest
}

fn cancel_at(boundary: Option<StreamBoundary>, kill_provider: bool) {
    let baseline = namespace_births();
    let mut window = HeadlessMutator::open_hosted_with_providers();
    let (_, identity) = prepared(&mut window, "Smoke");
    let mut hold: HostedTurnHold = window.hosted().hold_codex_turn(&identity, 1);
    window.press_key(Keysym::Return, None);
    if let Some(boundary) = boundary {
        for next in [
            StreamBoundary::TurnAccepted,
            StreamBoundary::FirstChunk,
            StreamBoundary::CompletionPending,
        ] {
            let receipt = hold.wait_at(&mut window, next);
            if next == boundary {
                break;
            }
            hold.release(&mut window, &receipt).unwrap();
        }
    } else {
        window.run_until(
            "the host allocation before its first stream acknowledgement",
            |window| window.hosted().host_pid(&identity).is_some(),
        );
    }
    let forest = held_forest(&window, &identity);
    if kill_provider {
        let provider = super::hosted::provider_pid(&window, &identity);
        // The held double has no expiry and cannot leave this boundary on its
        // own. Open its pidfd before killing it, so the signal names its birth.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, provider, 0) };
        assert!(fd >= 0);
        let fd = unsafe { OwnedFd::from_raw_fd(i32::try_from(fd).unwrap()) };
        assert_eq!(
            unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    fd.as_raw_fd(),
                    libc::SIGKILL,
                    std::ptr::null::<libc::siginfo_t>(),
                    0,
                )
            },
            0
        );
    }
    drop(hold);
    if boundary.is_some() {
        assert!(window.hosted().host_pid(&identity).is_none());
    } else {
        // No host receipt was captured: cancellation cannot remove an
        // unverified current host. The fixture still owns its exact child.
        assert!(window.hosted().host_pid(&identity).is_some());
    }
    assert!(window
        .mutator
        .chat_store
        .read_chat_spend(&identity)
        .loaded_or_missing()
        .codex_usd
        .is_empty());
    drop(window);
    await_retired(&forest, "the held chat's host and provider");
    // Early host admission can precede provider fork. Once its owner has
    // stopped and reaped the host, a complete namespace inventory catches
    // births the early snapshot could not yet name, including adopted orphans.
    wait_without_frontend("all later fixture births to retire", || {
        namespace_births().difference(&baseline).next().is_none()
    });
}

#[test]
fn cancelling_before_a_receipt_retires_the_owned_host() {
    seeddesk_test_seal::seal_test!();
    cancel_at(None, false);
}

#[test]
fn stale_host_admission_cannot_retire_the_current_guardian_child() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open_hosted_with_providers();
    let (_, identity) = prepared(&mut window, "Smoke");
    let mut hold = window.hosted().hold_codex_turn(&identity, 1);
    window.press_key(Keysym::Return, None);
    hold.wait_at(&mut window, StreamBoundary::TurnAccepted);
    let host = window.hosted().host_pid(&identity).unwrap();
    let forest = held_forest(&window, &identity);
    // A retained admission from an earlier host may even carry the same
    // recycled PID/socket. Its distinct nonce still forbids cancellation.
    hold.host.as_mut().unwrap().host_nonce = uuid::Uuid::new_v4().simple().to_string();
    drop(hold);
    assert_eq!(window.hosted().host_pid(&identity), Some(host));
    let mut descriptor = libc::pollfd {
        fd: forest[0].descriptor.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    assert_eq!(
        unsafe { libc::poll(&mut descriptor, 1, 0) },
        0,
        "stale admission killed the current host"
    );
    drop(window);
    await_retired(&forest, "the held chat's host and provider");
}

#[test]
fn cancelling_an_accepted_turn_retires_its_provider_forest() {
    seeddesk_test_seal::seal_test!();
    cancel_at(Some(StreamBoundary::TurnAccepted), false);
}

#[test]
fn cancelling_the_first_chunk_retires_its_provider_forest() {
    seeddesk_test_seal::seal_test!();
    cancel_at(Some(StreamBoundary::FirstChunk), false);
}

#[test]
fn cancelling_pending_completion_retires_its_provider_forest() {
    seeddesk_test_seal::seal_test!();
    cancel_at(Some(StreamBoundary::CompletionPending), false);
}

#[test]
fn cancelling_after_the_provider_dies_still_retires_its_host() {
    seeddesk_test_seal::seal_test!();
    cancel_at(Some(StreamBoundary::FirstChunk), true);
}
