use super::*;
use crate::test_jobs::catalog::Catalog;
use crate::{OwnerTarget, TestJobsAction, TestJobsPanel, TestJobsTab};

/// How often the open overview reads the pool again. A gate samples its jobs
/// every two seconds, so reading faster shows nothing new.
pub(super) const TEST_JOBS_REFRESH_INTERVAL: Duration = Duration::from_secs(2);
/// Scheduler health refreshes every 30s and goes stale at 90s; polling every 10s warns promptly
/// when closed without waking idle windows at the 2s overview cadence.
const TEST_JOBS_HEALTH_INTERVAL: Duration = Duration::from_secs(10);

/// Counts every panel mutation via DerefMut so TestJobsLayoutCache never reuses a stale layout,
/// even after changes that did not request a frame.
#[derive(Default)]
pub(crate) struct TestJobsSlot {
    panel: Option<TestJobsPanel>,
    changes: u64,
}

impl std::ops::Deref for TestJobsSlot {
    type Target = Option<TestJobsPanel>;

    fn deref(&self) -> &Self::Target {
        &self.panel
    }
}

impl std::ops::DerefMut for TestJobsSlot {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.changes = self.changes.wrapping_add(1);
        &mut self.panel
    }
}

impl TestJobsSlot {
    /// Mutable access without incrementing changes; per-turn polls call note_change() only on
    /// visual updates.
    fn untracked_mut(&mut self) -> Option<&mut TestJobsPanel> {
        self.panel.as_mut()
    }

    fn note_change(&mut self) {
        self.changes = self.changes.wrapping_add(1);
    }
}

/// Extra layout cache key beyond the panel itself: only listed chat names, geometry, and text
/// appearance invalidate the layout, so frequent frames elsewhere while a chat works reuse it.
struct TestJobsLayoutKey {
    changes: u64,
    chats: Vec<(String, Option<String>)>,
    sidebar: i32,
    width: u32,
    height: u32,
    top: i32,
    font: seeddesk_ui::text_layout::FaceId,
    face: seeddesk_ui::appearance::theme::FaceKey,
    text_size: seeddesk_ui::appearance::TextSize,
    theme: std::sync::Arc<seeddesk_ui::appearance::theme::Theme>,
    language: seeddesk_locale::Language,
}

impl PartialEq for TestJobsLayoutKey {
    fn eq(&self, other: &Self) -> bool {
        self.changes == other.changes
            && self.chats == other.chats
            && self.sidebar == other.sidebar
            && self.width == other.width
            && self.height == other.height
            && self.top == other.top
            && self.font == other.font
            && self.face == other.face
            && self.text_size == other.text_size
            && self.language == other.language
            && std::sync::Arc::ptr_eq(&self.theme, &other.theme)
    }
}

/// Shared layout cache for frames, hover, hit tests, and accessibility queries; rebuilding layout
/// per accessibility query across hundreds of places freezes the window for most of a second.
#[derive(Default)]
pub(crate) struct TestJobsLayoutCache {
    kept: std::cell::RefCell<Option<(TestJobsLayoutKey, std::rc::Rc<crate::TestJobsLayout>)>>,
    pub(crate) builds: std::cell::Cell<u64>,
}

impl Mutator {
    pub(crate) fn test_jobs_chat_title(&self) -> impl Fn(&str) -> Option<String> + '_ {
        |identity: &str| {
            self.chats
                .by_identity(identity)
                .map(|entry| entry.chat.title())
        }
    }

    pub(crate) fn test_jobs_layout(&self) -> Option<std::rc::Rc<crate::TestJobsLayout>> {
        let Some(panel) = self.test_jobs.as_ref() else {
            self.test_jobs_layout_cache.kept.borrow_mut().take();
            return None;
        };
        let height = self.content_page_height();
        let top = self.content_top();
        let title = self.test_jobs_chat_title();
        let key = TestJobsLayoutKey {
            changes: self.test_jobs.changes,
            chats: crate::test_jobs_named_chats(panel)
                .into_iter()
                .map(|identity| {
                    let named = title(&identity);
                    (identity, named)
                })
                .collect(),
            sidebar: self.sidebar_width,
            width: self.width,
            height,
            top,
            font: self.font.shape_identity(),
            face: self.font.chosen_face_key(),
            text_size: seeddesk_ui::appearance::text_size(),
            theme: seeddesk_ui::appearance::theme::current(),
            language: seeddesk_locale::presentation::preferences().language,
        };
        let cache = &self.test_jobs_layout_cache;
        if let Some((kept, layout)) = cache.kept.borrow().as_ref() {
            if *kept == key {
                return Some(std::rc::Rc::clone(layout));
            }
        }
        let layout = std::rc::Rc::new(crate::test_jobs_layout(
            panel,
            &self.test_jobs_chat_title(),
            &self.font,
            self.sidebar_width,
            self.width,
            height,
            top,
        ));
        cache.builds.set(cache.builds.get().wrapping_add(1));
        *cache.kept.borrow_mut() = Some((key, std::rc::Rc::clone(&layout)));
        Some(layout)
    }

    pub(super) fn open_test_jobs(&mut self) {
        if self.test_jobs.is_some() {
            return;
        }
        self.close_picker();
        self.close_template_dialog();
        self.close_chat_menu();
        self.close_changed_files();
        self.close_picture_viewer();
        self.close_find();
        self.cancel_chat_rename();
        self.manager_open = false;
        self.manager_detail = None;
        self.settings_open = false;
        self.close_wishlist();
        self.flake_hunt = None;
        self.close_release_gate();
        self.close_chat_search();
        *self.test_jobs = Some(TestJobsPanel {
            snapshot: self.test_jobs_last_snapshot.clone(),
            scheduler_cache: std::sync::Arc::clone(&self.test_jobs_read_cache),
            health: self.test_jobs_health.clone(),
            order: self.test_jobs_order,
            tab: self.test_jobs_tab,
            file_order: self.test_jobs_file_order,
            ..TestJobsPanel::default()
        });
        self.next_test_jobs_refresh = seeddesk_core::clock::behaviour();
        self.held_key = None;
        self.frames.invalidate();
        let _ = diagnostic_line("mutator_test_jobs_opened\n".to_owned());
    }

    pub(super) fn close_test_jobs(&mut self) {
        if let Some(panel) = self.test_jobs.take() {
            if panel.snapshot.is_some() {
                self.test_jobs_last_snapshot = panel.snapshot;
            }
            self.frames.invalidate();
        }
    }

    pub(super) fn test_jobs_poll_needed(&self, now: Instant) -> bool {
        self.test_jobs.is_some()
            || (!self.workers.filesystem.pending("test-jobs-read")
                && now >= self.next_test_jobs_refresh)
    }

    /// Poll scheduler health even while closed, and the pool while open.
    /// Both use the filesystem worker; outstanding reads are never duplicated.
    pub(super) fn poll_test_jobs(&mut self) {
        let panel_open = self.test_jobs.is_some();
        if panel_open {
            self.poll_test_jobs_catalog();
            self.poll_test_jobs_history();
        }
        let now = seeddesk_core::clock::behaviour();
        if now < self.next_test_jobs_refresh {
            return;
        }
        let shared = self.chat_store.shared_state_directory.clone();
        let canonical = self.project_root.clone();
        let scheduler_tab = self
            .test_jobs
            .as_ref()
            .is_some_and(|panel| panel.tab == TestJobsTab::Scheduler);
        let cache = self
            .test_jobs
            .as_ref()
            .map(|panel| std::sync::Arc::clone(&panel.scheduler_cache))
            .unwrap_or_else(|| std::sync::Arc::clone(&self.test_jobs_read_cache));
        // Uses scheduler_feed while fresh so the open page matches running gate lines on screen;
        // because an idle service pushes nothing, stale feeds fall back to reading disk.
        let pushed = panel_open
            .then(|| {
                self.scheduler_feed
                    .fresh_status(now, TEST_JOBS_REFRESH_INTERVAL)
                    .cloned()
            })
            .flatten();
        let queued = self.panel_reading_once(
            "test-jobs-read".to_owned(),
            move || {
                if !panel_open {
                    let health = crate::test_jobs::read_health(
                        &shared,
                        seeddesk_core::clock::wall_since_epoch().as_secs_f64(),
                    );
                    return (health, None, scheduler_tab);
                }
                let repositories = crate::test_jobs::configured_clones();
                let (health, snapshot) = match pushed {
                    Some(status) => crate::test_jobs::read_with_status(
                        &shared,
                        &canonical,
                        &repositories,
                        &cache,
                        Ok(status.as_ref().clone()),
                        seeddesk_core::clock::wall_since_epoch().as_secs_f64(),
                    ),
                    None => crate::test_jobs::read_with_health(
                        &shared,
                        &canonical,
                        &repositories,
                        &cache,
                    ),
                };
                (health, Some(snapshot), scheduler_tab)
            },
            |window, (health, snapshot, scheduler_tab)| {
                window.take_test_jobs_reading(health, snapshot, scheduler_tab);
            },
        );
        // Advance the refresh deadline unless an earlier read is already in
        // flight (`Ok(false)`), in which case `readiness.rs` holds off on this
        // deadline until the in-flight read completes and triggers immediately.
        if !matches!(queued, Ok(false)) {
            self.next_test_jobs_refresh = now
                + if panel_open {
                    TEST_JOBS_REFRESH_INTERVAL
                } else {
                    TEST_JOBS_HEALTH_INTERVAL
                };
        }
        self.disk_error(queued);
    }

    pub(crate) fn take_test_jobs_reading(
        &mut self,
        health: Vec<&'static str>,
        snapshot: Option<crate::test_jobs::Snapshot>,
        scheduler_tab: bool,
    ) {
        if self.test_jobs_health != health {
            self.test_jobs_health = health.clone();
            self.frames.invalidate();
        }
        // A reading that changes nothing the page shows leaves its
        // layout as it is: every change below is counted, and only
        // a change.
        let Some(panel) = self.test_jobs.untracked_mut() else {
            if let Some(snapshot) = snapshot {
                self.test_jobs_last_snapshot = Some(snapshot);
            }
            return;
        };
        let mut changed = false;
        if panel.health != health {
            panel.health = health;
            changed = true;
        }
        if let Some(snapshot) = snapshot {
            if !panel
                .snapshot
                .as_ref()
                .is_some_and(|shown| shown.shows_the_same(&snapshot, scheduler_tab))
            {
                panel.retain_scheduler_detail(&snapshot);
                self.test_jobs_last_snapshot = Some(snapshot.clone());
                panel.snapshot = Some(snapshot);
                *panel
                    .declared_cache
                    .get_mut()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                changed = true;
            }
        } else {
            // A closed-panel health poll finished after the panel was
            // opened: trigger the real full read immediately instead
            // of waiting a full refresh interval.
            self.next_test_jobs_refresh = seeddesk_core::clock::behaviour();
        }
        if changed {
            self.test_jobs.note_change();
            self.frames.invalidate();
        }
    }

    /// A single cancellable reader for all expanded rows. Queries coalesce
    /// while it runs. It returns prepared metric envelopes, never raw history.
    pub(super) fn poll_test_jobs_history(&mut self) {
        self.counting_test_jobs_changes(Self::poll_test_jobs_history_uncounted);
    }

    /// Runs a poll via untracked_mut and bumps the layout change counter only if frames were
    /// invalidated, ensuring the kept layout rebuilds only on visible changes.
    fn counting_test_jobs_changes(&mut self, poll: impl FnOnce(&mut Self)) {
        let before = self.frames.revision();
        poll(self);
        if self.frames.revision() != before {
            self.test_jobs.note_change();
        }
    }

    fn poll_test_jobs_history_uncounted(&mut self) {
        let now = now_unix_ms();
        let held = self.buttons.armed().is_some();
        let pointed = self.pointer_position.is_some_and(|(x, y)| {
            x >= f64::from(self.sidebar_width) && y >= f64::from(self.content_top())
        }) || self.buttons.armed().is_some();
        // Every change this makes to what the panel shows invalidates the
        // frame ([`TestJobsSlot::untracked_mut`]).
        let Some(panel) = self.test_jobs.untracked_mut() else {
            return;
        };
        if let Some((key, receiver)) = &panel.history_export {
            match receiver.try_recv() {
                Ok(result) => {
                    if let Some(detail) = panel.details.get_mut(key) {
                        detail.export_note = match result {
                            Ok(Some(path)) => crate::ui::view::panels_localization::format(
                                "jobs.history.saved",
                                &[("path", &path.display().to_string())],
                            ),
                            Ok(None) => String::new(),
                            Err(error) => error,
                        };
                        detail.invalidate_lines();
                    }
                    panel.history_export = None;
                    self.frames.invalidate();
                }
                Err(mpsc::TryRecvError::Disconnected) => panel.history_export = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        for detail in panel.details.values_mut() {
            if held {
                detail.requested.press(());
            } else {
                detail.requested.release();
            }
            if let Some(cache) = detail.requested.take_ready() {
                detail.cache = Some(cache);
                detail.invalidate_lines();
                self.frames.invalidate();
            }
            if let Some(cache) = detail
                .deferred
                .pointer(pointed || detail.selected.is_some())
            {
                detail.cache = Some(cache);
                detail.invalidate_lines();
                self.frames.invalidate();
            }
        }
        if let Some(reading) = &panel.history_read {
            match reading.receiver.try_recv() {
                Ok(result) => {
                    let reading = panel.history_read.take().expect("reading exists");
                    if let Some(detail) = panel.details.get_mut(&reading.key) {
                        if detail.query == reading.query {
                            detail.checked_at = now;
                            match result {
                                Ok(cache) => {
                                    let offered = if detail.dirty {
                                        detail.requested.offer(cache)
                                    } else {
                                        detail.deferred.offer(cache)
                                    };
                                    if let Some(cache) = offered {
                                        detail.cache = Some(cache);
                                    }
                                    detail.error = None;
                                }
                                Err(error) => {
                                    detail.deferred.discard_pending();
                                    detail.error = Some(error);
                                }
                            }
                            detail.dirty = false;
                            detail.invalidate_lines();
                            self.frames.invalidate();
                        }
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    let reading = panel.history_read.take().expect("reading exists");
                    if let Some(detail) = panel.details.get_mut(&reading.key) {
                        detail.invalidate_lines();
                        detail.error =
                            Some("The history reader stopped before it finished".to_owned());
                        detail.dirty = false;
                        detail.checked_at = now;
                    }
                    self.frames.invalidate();
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if panel.history_read.is_some() || panel.tab != TestJobsTab::Jobs {
            return;
        }
        let Some((&key, detail)) = panel
            .details
            .iter()
            .filter(|(_, detail)| {
                detail.dirty
                    || (detail.selected.is_none()
                        && now.saturating_sub(detail.checked_at) >= 30_000)
            })
            .min_by_key(|(_, detail)| (!detail.dirty, detail.checked_at))
        else {
            return;
        };
        let query = detail.query.clone();
        let previous = detail.cache.clone();
        let servers = panel
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.servers.clone())
            .unwrap_or_default();
        let shared = self.chat_store.shared_state_directory.clone();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancelled = cancel.clone();
        let requested = query.clone();
        let (sender, receiver) = mpsc::sync_channel(1);
        match thread::Builder::new()
            .name("mutator-job-history".to_owned())
            .spawn(move || {
                let result = crate::test_jobs::history::prepare(
                    &shared, &requested, &servers, now, &cancelled, previous,
                )
                .map_err(|error| format!("{error:#}"));
                let _ = sender.send(result);
            }) {
            Ok(_) => {
                panel.history_read = Some(crate::TestJobsHistoryRead {
                    key,
                    query,
                    receiver,
                    cancel,
                })
            }
            Err(error) => {
                if let Some(detail) = panel.details.get_mut(&key) {
                    detail.error = Some(error.to_string());
                    detail.dirty = false;
                    detail.checked_at = now;
                    detail.invalidate_lines();
                }
                self.frames.invalidate();
            }
        }
    }

    /// Reads the file/definition catalog once per panel open on a dedicated thread because listing
    /// tracked files via Git can wait behind busy-host work and must not block the window or saves.
    fn poll_test_jobs_catalog(&mut self) {
        self.counting_test_jobs_changes(Self::poll_test_jobs_catalog_uncounted);
    }

    fn poll_test_jobs_catalog_uncounted(&mut self) {
        // Every change this makes to what the panel shows invalidates the
        // frame ([`TestJobsSlot::untracked_mut`]).
        let Some(panel) = self.test_jobs.untracked_mut() else {
            return;
        };
        if let Some(receiver) = &panel.catalog_read {
            match receiver.try_recv() {
                Ok(reading) => {
                    panel.catalog_read = None;
                    panel.adopt_catalog(reading);
                    self.frames.invalidate();
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    panel.catalog_read = None;
                    panel.adopt_catalog(Err("the reading stopped before it finished".to_owned()));
                    self.frames.invalidate();
                }
            }
            return;
        }
        if panel.catalog.is_some() || !panel.tab.reads_catalog() {
            return;
        }
        let root = self.project_root.clone();
        let (sender, receiver) = mpsc::sync_channel(1);
        let spawned = thread::Builder::new()
            .name("mutator-test-jobs-catalog".to_owned())
            .spawn(move || {
                let _ = sender.send(read_test_jobs_catalog(&root));
            });
        match spawned {
            Ok(_) => panel.catalog_read = Some(receiver),
            Err(error) => {
                panel.adopt_catalog(Err(format!("{error}")));
                self.frames.invalidate();
            }
        }
    }

    /// Test helper: waits for the in-flight catalog read and adopts it so tests observe the exact
    /// reading with no background read outliving the test.
    #[cfg(test)]
    pub(crate) fn finish_test_jobs_catalog_read(&mut self) {
        let Some(panel) = self.test_jobs.as_mut() else {
            return;
        };
        let Some(receiver) = panel.catalog_read.take() else {
            return;
        };
        let reading = receiver
            .recv()
            .unwrap_or_else(|_| Err("the reading stopped before it finished".to_owned()));
        panel.adopt_catalog(reading);
        self.frames.invalidate();
    }

    pub(super) fn scroll_test_jobs(&mut self, rows: i32) {
        let Some(layout) = self.test_jobs_layout() else {
            return;
        };
        if let Some(panel) = self.test_jobs.as_mut() {
            let next = panel
                .scroll
                .min(layout.max_scroll)
                .saturating_add_signed(rows as isize)
                .min(layout.max_scroll);
            if next != panel.scroll {
                panel.scroll = next;
                self.frames.invalidate();
            }
        }
    }

    pub(super) fn act_on_test_jobs(&mut self, action: TestJobsAction) {
        if let TestJobsAction::History(key, crate::HistoryAction::Export) = action {
            self.export_test_job_history(key);
            return;
        }
        if let TestJobsAction::History(key, crate::HistoryAction::Copy) = action {
            if let Some(text) = self
                .test_jobs
                .as_ref()
                .and_then(|panel| panel.details.get(&key))
                .and_then(|detail| detail.copy_details())
            {
                self.set_clipboard(text);
            }
            return;
        }
        let Some(panel) = self.test_jobs.as_mut() else {
            return;
        };
        match action {
            TestJobsAction::SchedulerDetail(section, key) => {
                let current = panel
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.scheduler.as_ref())
                    .and_then(|result| result.as_ref().ok());
                if current.is_some_and(|status| crate::scheduler_has_detail(status, section, key)) {
                    let selected = (section, key);
                    panel.scheduler_detail = if panel.scheduler_detail == Some(selected) {
                        None
                    } else {
                        Some(selected)
                    };
                    self.frames.invalidate();
                }
            }
            TestJobsAction::History(key, action) => {
                if action == crate::HistoryAction::Toggle {
                    if panel.details.remove(&key).is_none() {
                        if let Some(job) = panel.snapshot.as_ref().and_then(|s| {
                            s.definitions
                                .iter()
                                .find(|job| crate::test_jobs::history::JobKey::of(&job.id) == key)
                        }) {
                            panel
                                .details
                                .insert(key, crate::TestJobDetail::new(job.id.clone()));
                        }
                    }
                } else if let Some(detail) = panel.details.get_mut(&key) {
                    detail.change(action);
                }
                if let Some(reading) = &panel.history_read {
                    if panel
                        .details
                        .get(&reading.key)
                        .is_none_or(|detail| detail.query != reading.query)
                    {
                        reading
                            .cancel
                            .store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                self.frames.invalidate();
            }
            TestJobsAction::Tab(tab) => self.show_test_jobs_tab(tab),
            TestJobsAction::SortBy(order) => {
                panel.order = order;
                panel.scroll = 0;
                self.test_jobs_order = order;
                self.frames.invalidate();
            }
            TestJobsAction::SortFilesBy(order) => {
                panel.file_order = order;
                panel.scroll = 0;
                self.test_jobs_file_order = order;
                self.frames.invalidate();
            }
            TestJobsAction::File(file) => {
                if !panel.unfolded.remove(&file) {
                    panel.unfolded.insert(file);
                }
                self.frames.invalidate();
            }
            TestJobsAction::Definition(job) => self.show_test_jobs_definition(job),
            TestJobsAction::Owner(link) => {
                // The link names the requester it was drawn for; one that
                // left since then, or whose row a newcomer took, leads
                // nowhere.
                let target = panel
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| crate::owner_target(snapshot, link));
                match target {
                    Some(OwnerTarget::MergeManager) => self.select_merge_manager(),
                    Some(OwnerTarget::Chat(identity)) => {
                        if let Err(error) = self.select_linked_chat(&identity) {
                            self.notice = Some(Notice::raw(format!("{error:#}")));
                            self.frames.invalidate();
                        }
                    }
                    None => {}
                }
            }
        }
        self.poll_test_jobs_history();
    }

    fn export_test_job_history(&mut self, key: crate::test_jobs::history::JobKey) {
        use crate::ui::view::panels_localization::text;
        let Some(panel) = self.test_jobs.as_mut() else {
            return;
        };
        if panel.history_export.is_some() {
            return;
        }
        let Some(detail) = panel.details.get_mut(&key) else {
            return;
        };
        let query = detail.query.clone();
        let servers = panel
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.servers.clone())
            .unwrap_or_default();
        let shared = self.chat_store.shared_state_directory.clone();
        let title = text("jobs.history.save_title").to_owned();
        let accept = text("jobs.history.save").to_owned();
        let kind = text("jobs.history.json").to_owned();
        let (sender, receiver) = mpsc::sync_channel(1);
        let now = now_unix_ms();
        match thread::Builder::new()
            .name("mutator-job-history-export".to_owned())
            .spawn(move || {
                let result = (|| -> anyhow::Result<Option<PathBuf>> {
                    let Some(destination) = choose_where_to_save_in_file_explorer(&SaveQuestion {
                        title: &title,
                        accept: &accept,
                        folder: None,
                        name: "test-job-history.jsonl",
                        kind: (&kind, &["*.jsonl"]),
                    })?
                    else {
                        return Ok(None);
                    };
                    crate::test_jobs::history::export(
                        &shared,
                        &query,
                        &servers,
                        now,
                        &destination.file,
                        destination.replace,
                    )?;
                    Ok(Some(destination.file))
                })()
                .map_err(|error| format!("{error:#}"));
                let _ = sender.send(result);
            }) {
            Ok(_) => {
                detail.export_note = text("jobs.history.saving").to_owned();
                detail.invalidate_lines();
                panel.history_export = Some((key, receiver));
            }
            Err(error) => {
                detail.export_note = error.to_string();
                detail.invalidate_lines();
            }
        }
        self.frames.invalidate();
    }

    /// Show `tab`, scrolled where the reader left it.
    fn show_test_jobs_tab(&mut self, tab: TestJobsTab) {
        let Some(panel) = self.test_jobs.as_mut() else {
            return;
        };
        if panel.tab != tab {
            panel.scrolls[panel.tab.index()] = panel.scroll;
            panel.tab = tab;
            panel.scroll = panel.scrolls[tab.index()];
            self.test_jobs_tab = tab;
            self.frames.invalidate();
        }
        // A page that shows the catalog starts reading it at once rather
        // than at the next poll.
        if tab.reads_catalog() {
            self.poll_test_jobs_catalog();
        }
    }

    /// Go to `job`'s card on the Definitions page, scrolled to its top and
    /// outlined.
    fn show_test_jobs_definition(&mut self, job: usize) {
        self.show_test_jobs_tab(TestJobsTab::Definitions);
        let width = crate::test_jobs_page_width(self.sidebar_width, self.width);
        let Some(panel) = self.test_jobs.as_mut() else {
            return;
        };
        let Some(line) = crate::definition_line(panel, &self.font, width, job) else {
            return;
        };
        panel.scroll = line;
        panel.highlighted = Some(job);
        self.frames.invalidate();
    }

    pub(super) fn handle_test_jobs_key(&mut self, event: KeyEvent) {
        let page = self
            .test_jobs_layout()
            .map_or(1, |layout| layout.page.max(1)) as i32;
        let step = |tab: TestJobsTab, by: isize| {
            let index = TestJobsTab::ALL
                .iter()
                .position(|each| *each == tab)
                .unwrap_or(0);
            TestJobsTab::ALL
                [(index as isize + by).rem_euclid(TestJobsTab::ALL.len() as isize) as usize]
        };
        let tab = self
            .test_jobs
            .as_ref()
            .map_or(TestJobsTab::default(), |panel| panel.tab);
        match event.keysym {
            Keysym::Left => self.show_test_jobs_tab(step(tab, -1)),
            Keysym::Right => self.show_test_jobs_tab(step(tab, 1)),
            Keysym::Up => self.scroll_test_jobs(-1),
            Keysym::Down => self.scroll_test_jobs(1),
            Keysym::Page_Up => self.scroll_test_jobs(-page),
            Keysym::Page_Down => self.scroll_test_jobs(page),
            Keysym::Home => self.scroll_test_jobs(i32::MIN / 2),
            Keysym::End => self.scroll_test_jobs(i32::MAX / 2),
            _ => {}
        }
    }
}

fn read_test_jobs_catalog(root: &Path) -> Result<Catalog, String> {
    crate::test_jobs::catalog::read_catalog_with(root, &crate::test_jobs::configured_clones())
        .map_err(|error| format!("{error:#}"))
}
