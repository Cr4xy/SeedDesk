use super::*;
use crate::chat_search::{ChatSearchPoll, ChatSearchRequest, ChatSearchSource, ChatSearchWorker};
use crate::{
    chat_search_layout, chat_search_offsets, local_day_of_ms, ChatSearchAction, ChatSearchLayout,
    ChatSearchOrder, ChatSearchPanel, ChatSearchScope,
};
use crate::{themed_metric, themed_text};

/// Worker retention after panel close (300s): avoids a ~1s store-reload penalty when bouncing
/// between results and Ctrl+Shift+F.
const CHAT_SEARCH_LINGER: Duration = Duration::from_secs(300);

fn chat_search_wheel_step() -> i32 {
    themed_metric(|spacing| spacing.window.chat_search_wheel_step)
}

pub(crate) struct ChatSearchIndex {
    pub(crate) worker: ChatSearchWorker,
    pub(crate) idle_since: Option<Instant>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChatSearchMemory {
    pub(crate) query: String,
    pub(crate) scope: ChatSearchScope,
    pub(crate) order: ChatSearchOrder,
}

/// A result the reader opened, waiting for its chat to be read back whole
/// before the find bar is put on the match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FindJump {
    pub(crate) identity: String,
    pub(crate) query: String,
    /// The message's place in the whole conversation.
    pub(crate) ordinal: usize,
    pub(crate) byte: usize,
}

pub(crate) fn is_chat_search_shortcut(keysym: Keysym, modifiers: Modifiers) -> bool {
    matches!(keysym, Keysym::f | Keysym::F)
        && modifiers.ctrl
        && modifiers.shift
        && !modifiers.alt
        && !modifiers.logo
}

impl ChatEntry {
    /// Includes archived chats; excludes chats still settling during creation (no log yet) or being
    /// deleted.
    pub(crate) fn is_searchable(&self) -> bool {
        !self.chat.deleting
            && !self.shared.liveness.is_settling()
            && !self.shared.tail.path.as_os_str().is_empty()
    }

    /// The ID the chat's worktree is found under: its directory's name,
    /// `chat-<number>-<identity>`, or the chat's identity alone where an
    /// older chat's directory was named another way.
    pub(crate) fn worktree_id(&self) -> &str {
        self.shared
            .directory
            .file_name()
            .filter(|name| chat_worktree_leaf_identity(name) == Some(self.identity()))
            .and_then(|name| name.to_str())
            .unwrap_or_else(|| self.identity())
    }
}

impl Mutator {
    /// Opens search (or selects all if already open), seeding the query from: active find bar,
    /// single-line conversation selection, or last saved search.
    pub(super) fn open_chat_search(&mut self) {
        if let Some(panel) = self.chat_search.as_mut() {
            panel.query.select_all();
            self.restart_caret();
            self.frames.invalidate();
            return;
        }
        let seed = self
            .find
            .as_ref()
            .map(|find| find.query.text().to_owned())
            .filter(|query| !query.is_empty())
            .or_else(|| self.selected_transcript_line_text())
            .unwrap_or_else(|| self.chat_search_memory.query.clone());
        self.close_picker();
        self.close_template_dialog();
        self.close_chat_menu();
        self.close_changed_files();
        self.close_picture_viewer();
        self.close_flake_gate();
        self.close_find();
        self.cancel_chat_rename();
        self.manager_open = false;
        self.manager_detail = None;
        self.settings_open = false;
        self.close_wishlist();
        self.flake_hunt = None;
        self.close_release_gate();
        *self.test_jobs = None;
        self.find_jump = None;
        self.held_key = None;
        self.chat_search = Some(ChatSearchPanel::new(
            &seed,
            self.chat_search_memory.scope,
            self.chat_search_memory.order,
        ));
        if self.chat_search_index.is_none() {
            match ChatSearchWorker::start() {
                Ok(worker) => {
                    self.chat_search_index = Some(ChatSearchIndex {
                        worker,
                        idle_since: None,
                    });
                }
                Err(error) => {
                    let _ = diagnostic_line(format!(
                        "mutator_chat_search_stopped reason={}\n",
                        serde_json::to_string(&format!("start: {error}")).unwrap_or_default()
                    ));
                    if let Some(panel) = self.chat_search.as_mut() {
                        panel.stopped = Some(crate::chat_search_stopped_notice());
                    }
                }
            }
        }
        if let Some(index) = self.chat_search_index.as_mut() {
            index.idle_since = None;
        }
        self.ask_chat_search();
        self.relist_chat_search();
        self.restart_caret();
        self.frames.invalidate();
        let _ = diagnostic_line(format!(
            "mutator_chat_search_opened seeded={}\n",
            !seed.is_empty()
        ));
    }

    pub(super) fn close_chat_search(&mut self) {
        let Some(panel) = self.chat_search.take() else {
            return;
        };
        self.chat_search_memory = ChatSearchMemory {
            query: panel.query.text().to_owned(),
            scope: panel.scope,
            order: panel.order,
        };
        if let Some(index) = self.chat_search_index.as_mut() {
            index.idle_since = Some(seeddesk_core::clock::behaviour());
        }
        self.restart_caret();
        self.frames.invalidate();
        let _ = diagnostic_line("mutator_chat_search_closed\n".to_owned());
    }

    fn chat_search_sources(&self) -> Arc<[ChatSearchSource]> {
        self.chats
            .iter()
            .filter(|entry| entry.is_searchable())
            .map(|entry| ChatSearchSource {
                identity: entry.identity().to_owned(),
                path: entry.shared.tail.path.clone(),
                activity_path: self.chat_store.activity_path(entry.identity()),
            })
            .collect()
    }

    fn ask_chat_search(&mut self) {
        let sources = self.chat_search_sources();
        let Some(panel) = self.chat_search.as_mut() else {
            return;
        };
        panel.generation = panel.generation.wrapping_add(1);
        panel.asked_query = panel.query.text().to_owned();
        let window = panel.period.and_then(|period| period.window());
        let request = ChatSearchRequest {
            generation: panel.generation,
            query: panel.asked_query.clone(),
            window,
            sources,
        };
        let asked = self
            .chat_search_index
            .as_ref()
            .is_some_and(|index| index.worker.ask(request));
        if !asked && self.chat_search_index.is_some() {
            self.chat_search_index = None;
            let _ = diagnostic_line("mutator_chat_search_stopped reason=\"gone\"\n".to_owned());
            if let Some(panel) = self.chat_search.as_mut() {
                panel.stopped = Some(crate::chat_search_stopped_notice());
            }
        }
    }

    pub(super) fn chat_search_poll_needed(&self, now: Instant) -> bool {
        self.find_jump.is_some()
            || (self.chat_search.is_some()
                && !self.chat_search_waits()
                && self
                    .chat_search_index
                    .as_ref()
                    .is_some_and(|index| index.worker.is_ready()))
            || (self.chat_search.is_none()
                && self
                    .chat_search_index
                    .as_ref()
                    .and_then(|index| index.idle_since)
                    .is_some_and(|since| {
                        now.saturating_duration_since(since) >= CHAT_SEARCH_LINGER
                    }))
    }

    pub(super) fn poll_chat_search(&mut self) {
        self.poll_chat_search_reports();
        self.finish_find_jump();
        if self.chat_search.is_none()
            && self
                .chat_search_index
                .as_ref()
                .and_then(|index| index.idle_since)
                .is_some_and(|since| {
                    seeddesk_core::clock::behaviour_since(since) >= CHAT_SEARCH_LINGER
                })
        {
            self.chat_search_index = None;
            let _ = diagnostic_line("mutator_chat_search_released\n".to_owned());
        }
    }

    fn poll_chat_search_reports(&mut self) {
        // Unread reports keep their place in the worker's queue.
        if self.chat_search.is_none() || self.chat_search_waits() {
            return;
        }
        let mut changed = false;
        while let Some(index) = self.chat_search_index.as_ref() {
            match index.worker.poll() {
                ChatSearchPoll::Event(event) => {
                    if let crate::chat_search::ChatSearchEvent::Stopped { reason } = &event {
                        let _ = diagnostic_line(format!(
                            "mutator_chat_search_stopped reason={}\n",
                            serde_json::to_string(reason).unwrap_or_default()
                        ));
                    }
                    if let Some(panel) = self.chat_search.as_mut() {
                        changed |= panel.adopt(event);
                    }
                }
                ChatSearchPoll::Empty => break,
                ChatSearchPoll::Gone => {
                    self.chat_search_index = None;
                    if let Some(panel) = self.chat_search.as_mut() {
                        if !panel.finished && panel.stopped.is_none() {
                            let _ = diagnostic_line(
                                "mutator_chat_search_stopped reason=\"gone\"\n".to_owned(),
                            );
                            panel.stopped = Some(crate::chat_search_stopped_notice());
                        }
                    }
                    changed = true;
                    break;
                }
            }
        }
        if changed {
            self.relist_chat_search();
        }
    }

    fn relist_chat_search(&mut self) {
        let today = local_day_of_ms(now_unix_ms());
        let chats = &self.chats;
        if let Some(panel) = self.chat_search.as_mut() {
            panel.relist(chats, today);
            self.frames.invalidate();
        }
    }

    #[cfg(test)]
    pub(crate) fn finish_chat_search(&mut self) {
        loop {
            let Some(panel) = self.chat_search.as_ref() else {
                return;
            };
            if panel.stopped.is_some() || (panel.finished && panel.answered == panel.generation) {
                return;
            }
            let Some(index) = self.chat_search_index.as_ref() else {
                return;
            };
            let deadline = crate::tests_prelude::test_deadline(std::time::Duration::from_secs(30));
            let event = index
                .worker
                .wait_with(|| seeddesk_test_seal::hang_guard::passed(deadline));
            match event {
                ChatSearchPoll::Event(event) => {
                    if let Some(panel) = self.chat_search.as_mut() {
                        panel.adopt(event);
                    }
                }
                ChatSearchPoll::Gone | ChatSearchPoll::Empty => {
                    self.chat_search_index = None;
                }
            }
            self.relist_chat_search();
        }
    }

    pub(super) fn chat_search_layout(&self) -> Option<ChatSearchLayout> {
        let panel = self.chat_search.as_ref()?;
        Some(chat_search_layout(
            panel,
            self.sidebar_width,
            self.content_viewport().map_or(self.width, |layout| {
                (layout.viewport.x + layout.viewport.width).max(1) as u32
            }),
            self.content_page_height(),
            self.content_top(),
        ))
    }

    /// Dispatches worker search and immediately populates results with synchronous worktree-ID
    /// matches (selecting the first for Enter).
    pub(super) fn chat_search_query_changed(&mut self) {
        self.ask_chat_search();
        self.relist_chat_search();
        if let Some(panel) = self.chat_search.as_mut() {
            if panel.lists_worktree() {
                panel.highlight_first();
                panel.scroll = 0;
            }
        }
        self.restart_caret();
        self.frames.invalidate();
    }

    pub(super) fn scroll_chat_search(&mut self, pixels: i32) {
        let Some(max_scroll) = self.chat_search_layout().map(|layout| layout.max_scroll) else {
            return;
        };
        let Some(panel) = self.chat_search.as_mut() else {
            return;
        };
        let next = panel.scroll.saturating_add(pixels).clamp(0, max_scroll);
        if next != panel.scroll {
            panel.scroll = next;
            self.frames.invalidate();
        }
    }

    pub(super) fn wheel_chat_search(&mut self, steps: i32) {
        self.scroll_chat_search(steps.saturating_mul(chat_search_wheel_step()));
    }

    fn step_chat_search(&mut self, by: i32) {
        let Some(place) = self
            .chat_search
            .as_mut()
            .and_then(|panel| panel.step_highlight(by))
        else {
            return;
        };
        self.reveal_chat_search_place(place);
        self.frames.invalidate();
    }

    fn reveal_chat_search_place(&mut self, (listed, quote): (usize, usize)) {
        let Some(list) = self.chat_search_layout().map(|layout| layout.list) else {
            return;
        };
        let Some(panel) = self.chat_search.as_mut() else {
            return;
        };
        let (card, offset) = chat_search_offsets(panel, listed, quote);
        let quote_top = card + offset;
        let quote_bottom = quote_top + seeddesk_ui::appearance::metric(26);
        let margin = seeddesk_ui::appearance::metric(12);
        if quote_top - margin < panel.scroll {
            panel.scroll = (if quote == 0 { card } else { quote_top - margin }).max(0);
        } else if quote_bottom + margin > panel.scroll + list.height {
            panel.scroll = (quote_bottom + margin - list.height).max(0);
        }
    }

    /// Key handler while search is open: query input keeps focus while arrows navigate quotes,
    /// Enter opens, and Tab cycles scopes.
    pub(super) fn handle_chat_search_key(&mut self, event: KeyEvent) {
        let ctrl_shortcut = self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo;
        let command = mutator_text_field_command(event.keysym, self.modifiers);
        match event.keysym {
            Keysym::Return | Keysym::KP_Enter => self.open_highlighted_chat_search_result(),
            Keysym::Down => self.step_chat_search(1),
            Keysym::Up => self.step_chat_search(-1),
            Keysym::Page_Up | Keysym::Page_Down => {
                let page = self
                    .chat_search_layout()
                    .map_or(1, |layout| (layout.list.height * 4 / 5).max(1));
                self.scroll_chat_search(if event.keysym == Keysym::Page_Up {
                    -page
                } else {
                    page
                });
            }
            Keysym::Tab | Keysym::ISO_Left_Tab => {
                let forward = !self.modifiers.shift && event.keysym == Keysym::Tab;
                let scope = self
                    .chat_search
                    .as_ref()
                    .map(|panel| panel.scope.stepped(forward));
                if let Some(scope) = scope {
                    self.act_on_chat_search(ChatSearchAction::Scope(scope));
                }
            }
            Keysym::f | Keysym::F if ctrl_shortcut => self.open_chat_search(),
            _ if matches!(command, Some(TextFieldCommand::Edit(_))) => {
                let Some(TextFieldCommand::Edit(edit)) = command else {
                    unreachable!();
                };
                let Some(panel) = self.chat_search.as_mut() else {
                    return;
                };
                panel.query.apply(edit);
                if edit.changes_text() {
                    self.chat_search_query_changed();
                } else {
                    self.restart_caret();
                    self.frames.invalidate();
                }
            }
            _ if command == Some(TextFieldCommand::Copy) => {
                let selected = self
                    .chat_search
                    .as_ref()
                    .and_then(|panel| panel.query.selected_text())
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned);
                if let Some(text) = selected {
                    let _ =
                        diagnostic_line(format!("mutator_clipboard_copy bytes={}\n", text.len()));
                    self.set_clipboard(text);
                }
            }
            _ if command == Some(TextFieldCommand::Cut) => {
                let selected = self
                    .chat_search
                    .as_ref()
                    .and_then(|panel| panel.query.selected_text())
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned);
                if let Some(text) = selected {
                    let bytes = text.len();
                    if self.set_clipboard(text) {
                        let _ = diagnostic_line(format!("mutator_clipboard_cut bytes={bytes}\n"));
                        if let Some(panel) = self.chat_search.as_mut() {
                            panel.query.delete_selection();
                        }
                        self.chat_search_query_changed();
                    }
                }
            }
            _ if command == Some(TextFieldCommand::Paste) => self.paste_chat_search_query(),
            _ if !self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo => {
                let Some(text) = event.utf8 else {
                    return;
                };
                let typed = text
                    .chars()
                    .filter(|character| !character.is_control())
                    .collect::<String>();
                if !typed.is_empty() {
                    self.insert_chat_search_text(&typed);
                }
            }
            _ => {}
        }
    }

    fn paste_chat_search_query(&mut self) {
        if let Some(text) = self.owned_clipboard_text() {
            let text = sanitize_clipboard_text(&text);
            if !text.is_empty() {
                self.insert_chat_search_text(&text);
            }
            return;
        }
        if let Err(PanelPasteRefusal::Reported(message)) = self.request_panel_clipboard_text(
            "mutator-chat-search-clipboard-reader",
            "search query",
            CHAT_SEARCH_PASTE_TARGET,
        ) {
            self.notice = Some(message);
            self.frames.invalidate();
        }
    }

    pub(super) fn insert_chat_search_text(&mut self, text: &str) -> bool {
        let Some(panel) = self.chat_search.as_mut() else {
            return false;
        };
        if editor_bytes_after_replacement(&panel.query, text.len()) > MAX_TRANSCRIPT_FIND_BYTES
            || panel.query.try_insert_str(text).is_err()
        {
            let _ = diagnostic_line(format!(
                "mutator_chat_search_query_refused limit={MAX_TRANSCRIPT_FIND_BYTES}\n"
            ));
            return false;
        }
        self.chat_search_query_changed();
        true
    }

    pub(super) fn act_on_chat_search(&mut self, action: ChatSearchAction) {
        match action {
            ChatSearchAction::Field => {
                if let Some(position) = self.pointer_position {
                    self.click_chat_search_field(position.0);
                }
            }
            ChatSearchAction::Scope(scope) => {
                let Some(panel) = self.chat_search.as_mut() else {
                    return;
                };
                if panel.scope != scope {
                    panel.scope = scope;
                    panel.scroll = 0;
                    self.relist_chat_search();
                }
            }
            ChatSearchAction::Order => {
                let Some(panel) = self.chat_search.as_mut() else {
                    return;
                };
                panel.order = panel.order.next();
                panel.scroll = 0;
                self.relist_chat_search();
            }
            ChatSearchAction::Period(period) => {
                let Some(panel) = self.chat_search.as_mut() else {
                    return;
                };
                panel.period = if panel.period == Some(period) {
                    None
                } else {
                    Some(period)
                };
                self.ask_chat_search();
                self.frames.invalidate();
            }
            ChatSearchAction::AllDays => {
                let Some(panel) = self.chat_search.as_mut() else {
                    return;
                };
                if panel.period.take().is_some() {
                    self.ask_chat_search();
                    self.frames.invalidate();
                }
            }
            ChatSearchAction::Chat(listed) => self.open_chat_search_row(listed, 0),
            ChatSearchAction::Snippet(listed, row) => self.open_chat_search_row(listed, row),
            ChatSearchAction::Strip(listed, bin) => {
                let ordinal = self.chat_search.as_ref().and_then(|panel| {
                    let (_, hit) = panel.result(listed)?;
                    hit.strip.get(bin)?.first
                });
                if let Some(ordinal) = ordinal {
                    self.open_chat_search_result(listed, Some(ordinal));
                }
            }
        }
    }

    fn click_chat_search_field(&mut self, x: f64) {
        let Some(field) = self.chat_search_layout().map(|layout| layout.field) else {
            return;
        };
        let extend = self.modifiers.shift;
        let size = themed_text(|typography| typography.search.field);
        let inset = seeddesk_ui::appearance::metric(12);
        {
            let Some(panel) = self.chat_search.as_mut() else {
                return;
            };
            let room = (field.width - inset * 2).max(1) as f32;
            let caret = crate::ui::paint::text_layout::editor_hit(
                &self.font,
                &panel.query,
                size,
                room,
                (x - f64::from(field.x + inset)) as f32,
            );
            panel.query.place_caret_position(caret, extend);
        }
        self.restart_caret();
        self.frames.invalidate();
    }

    fn open_highlighted_chat_search_result(&mut self) {
        let place = self
            .chat_search
            .as_ref()
            .and_then(ChatSearchPanel::highlighted_place);
        if let Some((listed, row)) = place {
            self.open_chat_search_row(listed, row);
        }
    }

    fn open_chat_search_row(&mut self, listed: usize, row: usize) {
        let opened = self.chat_search.as_ref().and_then(|panel| {
            let (entry, hit) = panel.result(listed)?;
            if entry.worktree_row(row).is_some() || entry.title_row(hit, row).is_some() {
                return Some(None);
            }
            Some(Some(entry.quote_row(hit, row)?.ordinal))
        });
        if let Some(ordinal) = opened {
            self.open_chat_search_result(listed, ordinal);
        }
    }

    fn open_chat_search_result(&mut self, listed: usize, ordinal: Option<usize>) {
        let Some((identity, query, byte)) = self.chat_search.as_ref().and_then(|panel| {
            let (_, hit) = panel.result(listed)?;
            Some((
                hit.identity.clone(),
                panel.answered_query.clone(),
                hit.snippets
                    .iter()
                    .find(|snippet| Some(snippet.ordinal) == ordinal)
                    .map_or(0, |snippet| snippet.byte),
            ))
        }) else {
            return;
        };
        self.close_chat_search();
        match self.select_linked_chat(&identity) {
            Ok(_) => {
                self.find_jump = ordinal.map(|ordinal| FindJump {
                    identity: identity.clone(),
                    query,
                    ordinal,
                    byte,
                });
                let _ = diagnostic_line(format!(
                    "mutator_chat_search_result_opened chat={identity}\n"
                ));
                self.finish_find_jump();
            }
            Err(error) => {
                self.notice = Some(Notice::raw(format!("{error:#}")));
                self.frames.invalidate();
            }
        }
    }

    /// Positions the find bar on a pending FindJump once the chat is active and loaded; triggers a
    /// durable reader fetch first if the global ordinal is outside the rendered window.
    pub(super) fn finish_find_jump(&mut self) {
        let Some(jump) = self.find_jump.clone() else {
            return;
        };
        let Some(index) = self.active_chat else {
            self.find_jump = None;
            return;
        };
        if self.chats[index].identity() != jump.identity || self.chat_search.is_some() {
            self.find_jump = None;
            return;
        }
        let anchor = crate::HistoryAnchor {
            message: jump.ordinal,
            byte: jump.byte,
        };
        let contains = self.chats[index]
            .chat
            .history_window
            .as_ref()
            .is_some_and(|window| window.contains(anchor));
        // A complete recent prefix already holds the exact original text.
        // Pin that painted source while the durable window is read, but let
        // its find bar address the match immediately.
        let chat = &self.chats[index].chat;
        let already_visible = contains
            || (chat.reader_base() == 0
                && chat.core.transcript_base == 0
                && !chat
                    .core
                    .truncated_transcript_ordinals
                    .contains(&anchor.message)
                && chat
                    .core
                    .messages
                    .get(anchor.message)
                    .zip(chat.reader_messages().get(anchor.message))
                    .is_some_and(|(original, visible)| {
                        original.text == visible.text && anchor.byte <= visible.text.len()
                    }));
        let pending = self.chats[index].chat.history_request;
        if pending != Some(anchor) && (!contains || pending.is_some()) {
            self.request_history_window(index, anchor);
        }
        let reading = self.transcript_restore.as_ref().is_some_and(|restore| {
            restore.identity == jump.identity
                && restore.history_generation == Some(self.chats[index].chat.history_generation)
        }) || (self.chats[index].chat.history_request.is_some()
            && self
                .transcript_restore_queue
                .iter()
                .any(|queued| *queued == jump.identity));
        if reading && !already_visible {
            return;
        }
        let Some(jump) = self.find_jump.take() else {
            return;
        };
        if !self.find_is_offered() {
            return;
        }
        let mut find = TranscriptFind::new();
        if find.query.try_insert_str(&jump.query).is_err() {
            return;
        }
        self.find = Some(find);
        self.expand_found_activity();
        // Set Held scroll before searching so layout materializes the target message.
        self.chats[index].chat.scroll = TranscriptScroll::Held {
            message: jump.ordinal,
            pixels: 0,
        };
        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
        let content_top = self.transcript_top();
        let rows = self.field_rows();
        let thinking = self.thinking_step.is_some();
        let chat = &self.chats[index].chat;
        let layout = layout_transcript(
            &self.font,
            chat,
            self.sidebar_width,
            width,
            self.question_transcript_height(),
            content_top,
            thinking,
            chat_background_tasks_block(&self.chats[index]),
            rows,
            self.scale,
        );
        let line = jump
            .ordinal
            .checked_sub(layout.base)
            .and_then(|block| layout.line_starts.get(block).copied());
        if line.is_none() {
            self.notice = Some(Notice::navigation_text(
                "notice.could_not_show_this_history_match_search_again_t_20ffdc",
            ));
            return;
        }
        if let Some(find) = self.find.as_mut() {
            find.cursor = Some(TextPosition {
                line: line.unwrap_or(0),
                byte: 0,
            });
        }
        self.chats[index].chat.selection = None;
        self.refresh_find();
        self.reveal_current_find();
        self.restart_caret();
        self.frames.invalidate();
        let _ = diagnostic_line(format!(
            "mutator_chat_search_match_shown kept={}\n",
            line.is_some()
        ));
    }
}
