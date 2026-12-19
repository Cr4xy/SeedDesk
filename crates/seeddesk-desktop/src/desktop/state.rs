use super::*;

/// Opaque contents of `DesktopState::generation_state` for this generation. Known fields are
/// required (missing one refuses migration, leaving the running desktop intact); unknown fields are
/// carried through untouched so older generations can still activate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GenerationProcessIdentity {
    pub(super) pid: u32,
    pub(super) start_ticks: u64,
}

pub(super) static GENERATION_PROCESS_IDENTITY: LazyLock<GenerationProcessIdentity> =
    LazyLock::new(|| {
        let pid = std::process::id();
        let start_ticks = fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| seeddesk_core::session_control::process_start_ticks(&stat).ok())
            .unwrap_or(0);
        GenerationProcessIdentity { pid, start_ticks }
    });

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ShutdownConfirmationChoice {
    #[default]
    Cancel,
    ShutDown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ShutdownConfirmation {
    pub(super) owner: GenerationProcessIdentity,
    pub(super) output: usize,
    pub(super) restore_focus: Option<u64>,
    pub(super) choice: ShutdownConfirmationChoice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ShutdownProgressStage {
    Grace,
    NeedsAttention,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ShutdownOperation {
    QueryParticipants,
    CloseWindow { window: u64 },
    StopCapture { capture: u64 },
    EndParticipants,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ShutdownTransaction {
    pub(super) owner: GenerationProcessIdentity,
    pub(super) transaction: u64,
    pub(super) output: usize,
    pub(super) stage: ShutdownProgressStage,
    pub(super) grace_remaining_micros: u64,
    pub(super) asked_windows: BTreeSet<u64>,
    pub(super) asked_captures: BTreeSet<u64>,
    pub(super) pending: VecDeque<ShutdownOperation>,
    pub(super) query_sent: bool,
    pub(super) end_sent: bool,
    /// Visible blocker when window count exceeds transaction capacity; never auto-pick destructive
    /// action.
    pub(super) capacity_exhausted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ShutdownState {
    Confirmation(ShutdownConfirmation),
    Running(ShutdownTransaction),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ShutdownConfirmationLayout {
    pub(super) panel: Rect,
    pub(super) cancel: Rect,
    pub(super) shutdown: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ShutdownProgressLayout {
    pub(super) panel: Rect,
    pub(super) wait: Option<Rect>,
    pub(super) cancel: Rect,
    pub(super) anyway: Option<Rect>,
}

pub(super) fn shutdown_panel(
    output: Rect,
    preferred_width: i32,
    preferred_height: i32,
) -> Option<Rect> {
    if output.width <= 0 || output.height <= 0 {
        return None;
    }
    let margin = shell_metric(|s| s.shutdown_panel_margin);
    let horizontal_margin = margin.min(output.width.saturating_sub(1) / 2);
    let vertical_margin = margin.min(output.height.saturating_sub(1) / 2);
    let width = preferred_width
        .min(output.width - horizontal_margin * 2)
        .max(1);
    let height = preferred_height
        .min(output.height - vertical_margin * 2)
        .max(1);
    Some(Rect {
        x: output.x + (output.width - width) / 2,
        y: output.y + (output.height - height) / 2,
        width,
        height,
    })
}

pub(super) fn shutdown_confirmation_layout(output: Rect) -> Option<ShutdownConfirmationLayout> {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let s = shell_spacing();
    let panel = shutdown_panel(
        output,
        shell_px(s.shutdown_confirmation_width),
        shell_px(s.shutdown_confirmation_height),
    )?;
    let inset = shell_px(s.shutdown_panel_padding).min(panel.width.saturating_sub(1) / 2);
    let room = (panel.width - inset * 2).max(1);
    let gap = shell_px(s.shutdown_button_gap).min(room.saturating_sub(1));
    let button_width = ((room - gap) / 2).max(1);
    let height = shell_px(s.shutdown_button_height).min(panel.height).max(1);
    let y = panel.bottom() - inset.min(panel.height.saturating_sub(height)) - height;
    let cancel = Rect {
        x: panel.x + inset,
        y,
        width: button_width,
        height,
    };
    let shutdown = Rect {
        x: cancel.right() + gap,
        y,
        width: (panel.right() - inset - (cancel.right() + gap)).max(1),
        height,
    };
    Some(ShutdownConfirmationLayout {
        panel,
        cancel,
        shutdown,
    })
}

pub(super) fn shutdown_progress_layout(
    output: Rect,
    stage: ShutdownProgressStage,
) -> Option<ShutdownProgressLayout> {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let s = shell_spacing();
    let height = shell_px(s.shutdown_progress_attention_height);
    let mut panel = shutdown_panel(output, shell_px(s.shutdown_progress_width), height)?;
    // Keep the status plate at the foot of the work area beside the bar (not mid-dialog), still
    // using the bounds helper on screens too short for the preferred margin.
    let bar = if fits_bar(output) {
        shell_px(s.bar_height)
    } else {
        0
    };
    panel.y =
        (output.bottom() - bar - shell_px(s.shutdown_panel_margin) - panel.height).max(output.y);
    let inset = shell_px(s.shutdown_panel_padding).min(panel.width.saturating_sub(1) / 2);
    let room = (panel.width - inset * 2).max(1);
    let gap = shell_px(s.shutdown_button_gap).min(room.saturating_sub(1));
    let button_width = ((room - gap) / 2).max(1);
    let button_height = shell_px(s.shutdown_button_height).min((panel.height / 2 - gap).max(1));
    let y = panel.bottom() - inset.min(panel.height.saturating_sub(button_height)) - button_height;
    let cancel = Rect {
        x: panel.x + inset,
        y: y - gap - button_height,
        width: room,
        height: button_height,
    };
    let wait = Rect {
        x: panel.x + inset,
        y,
        width: button_width,
        height: button_height,
    };
    let anyway = Rect {
        x: wait.right() + gap,
        y,
        width: (room - button_width - gap).max(1),
        height: button_height,
    };
    Some(ShutdownProgressLayout {
        panel,
        wait: (stage == ShutdownProgressStage::NeedsAttention).then_some(wait),
        cancel,
        anyway: (stage == ShutdownProgressStage::NeedsAttention).then_some(anyway),
    })
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct BarScroll {
    pub(super) first: usize,
    pub(super) remainder: f64,
    pub(super) target: Option<BarTarget>,
}

/// What a finished appearance job answered, handed on until its owner's Poll
/// takes it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct FinishedAppearanceJob {
    pub(super) owner: DesktopApplicationInstance,
    pub(super) job: u64,
    pub(super) reply: serde_json::Value,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct GenerationState {
    #[serde(default)]
    pub(super) desktop_watches: desktop_access::Watches,
    /// Choices for live canonical windows; never written to preferences.
    #[serde(default)]
    pub(super) keyboard_layout_memory: KeyboardLayoutMemory,
    #[serde(default)]
    pub(super) window_recovery: WindowRecoveryState,
    #[serde(default)]
    pub(super) resource_open: resource_open::ResourceOpenState,
    /// Dragged file transfers waiting on the protected question card for
    /// SeedDesk's own places.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) own_files_transfers: Vec<OwnFilesTransfer>,
    #[serde(default)]
    pub(super) email_compose: email_compose::service::State,
    /// The launches and programs already told that a request to send
    /// something out through another program was refused.
    #[serde(default)]
    pub(super) outward_refusals: outward::OutwardRefusals,
    #[serde(default)]
    pub(super) camera: super::camera_policy::CameraAuthority,
    #[serde(default)]
    pub(super) background_portal: super::background_runtime::BackgroundRuntime,
    #[serde(default)]
    pub(super) keyboard_capture: KeyboardCaptureState,
    #[serde(default)]
    pub(super) layer_panels: LayerPanelState,
    #[serde(default)]
    pub(super) display_color: DisplayColorState,
    #[serde(default)]
    pub(super) bar_scroll: BTreeMap<String, BarScroll>,
    #[serde(default)]
    pub(super) window_list_scroll: Option<i32>,
    #[serde(default)]
    pub(super) window_list_selected: Option<u64>,
    #[serde(default)]
    pub(super) media_warnings: Vec<MediaWarning>,
    /// The last completed media-key selection, refreshed when the broker
    /// asks this generation to hand its private state to a successor.
    #[serde(default)]
    pub(super) media_recall: media::TransportRecall,
    #[serde(default)]
    pub(super) next_media_warning: u64,
    /// Polls held at export; restored once (unanswered ones report reload), then cleared.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) held_appearance_polls: Vec<u64>,
    /// Generation ID of exporter so a generation re-importing its own state ignores
    /// held_appearance_polls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) held_appearance_polls_holder: Option<String>,
    /// The service requests of held appearance Polls whose answer was
    /// decided when the broker asked for this state, with it, given by the
    /// generation that restores it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) answered_appearance_polls: Vec<(u64, serde_json::Value)>,
    /// What finished appearance jobs answered that their owners' Polls had
    /// not taken yet, kept for those Polls by the generation that restores it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) finished_appearance_jobs: Vec<FinishedAppearanceJob>,
    #[serde(default)]
    pub(super) media_warning_press: Option<(u64, bool)>,

    /// Retain an unconfirmed save across replacement of the desktop worker.
    #[serde(default)]
    pub(super) mouse_preferences_unsaved: bool,
    /// Which window chose each mouse control last, across reloads.
    #[serde(default)]
    pub(super) mouse_choice_authority: super::mouse_policy::MouseChoiceAuthority,
    /// Whether the locale preferences reached the disk, across reloads.
    #[serde(default)]
    pub(super) locale_save: super::locale_settings::LocaleSave,
    #[serde(default)]
    pub(super) tablet_preferences_unsaved: bool,
    #[serde(default)]
    pub(super) onscreen_keyboard_visible: bool,
    #[serde(default)]
    pub(super) preferences_read_error: Option<String>,
    #[serde(default)]
    pub(super) preferences_recovery_base: Option<serde_json::Value>,
    /// A migrated generation must ignore a delayed pre-recovery load notice.
    #[serde(default)]
    pub(super) preferences_recovery_complete: bool,
    /// Placeholder frames for incoming windows and their retained state.
    #[serde(default)]
    pub(super) launches: LaunchPlaceholders,
    #[serde(default)]
    pub(super) dropdown_terminal: DropdownTerminal,
    /// The camera inset's launch, window, and associated recording.
    #[serde(default)]
    pub(super) camera_inset: CameraInset,
    #[serde(default)]
    pub(super) scratchpad: Scratchpad,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) tab_groups: Vec<TabGroup>,
    #[serde(default)]
    pub(super) application_shortcuts: ApplicationShortcuts,
    #[serde(default)]
    pub(super) network_monitor: seeddesk_portal_policy::network::Subscriptions,
    #[serde(default)]
    pub(super) mouse_buttons: MouseButtons,
    #[serde(default)]
    pub(super) desktop_shortcut_save: Option<DesktopShortcutSave>,
    #[serde(default)]
    pub(super) autostart: StartupSession,
    #[serde(default)]
    pub(super) display_trial_bars: Option<BTreeSet<String>>,
    /// The edges the bars stand on while a display change is being tried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) display_trial_edges: Option<BTreeMap<String, BarEdge>>,
    /// The edges other than the ordinary one the bars stood on when their
    /// windows were last settled against them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) settled_bar_edges: BTreeMap<String, BarEdge>,
    #[serde(default)]
    pub(super) display_prompt: Option<(u64, bool)>,
    // Settling the broker prompt assigns the first identity; deserialization must not invent one.
    #[serde(default)]
    pub(super) display_surface: Option<SurfaceIdentity>,
    #[serde(default)]
    pub(super) display_notice_dismissed: u64,
    #[serde(default)]
    pub(super) display_focus_keep: bool,
    #[serde(default)]
    pub(super) display_previous_focus: Option<u64>,
    #[serde(default)]
    pub(super) display_controls_wait_micros: u64,
    #[serde(default)]
    pub(super) power: PowerPolicy,
    #[serde(default)]
    pub(super) automatic_display: AutomaticDisplayPolicy,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) drag: Option<WindowDrag>,
    /// Title-bar press on an arranged window below the drag threshold; waits here before disturbing
    /// the slot until pointer motion distinguishes a drag from a focus click.
    #[serde(default)]
    pub(super) pending_drag: Option<PendingWindowDrag>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) resize: Option<WindowResize>,
    /// Index into `DesktopState::outputs` of the output whose menu is open.
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) menu_output: Option<usize>,
    /// Whether a Super is down and has been the only key pressed since it went
    /// down, which is what makes letting it go the bare tap that works the
    /// menu.
    pub(super) super_tap: bool,
    /// The lock screen, while it stands over every output. It clears keyboard
    /// focus, takes every key and every pointer press, and is lifted by
    /// nothing but the session passphrase.
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) lock: Option<Lock>,
    /// Temporary recovery keyboard; saved preferences remain untouched.
    #[serde(default)]
    pub(super) lock_keyboard: Option<KeyboardChoice>,
    /// Non-secret display metadata only; credential stays in a wiped process-local buffer in
    /// crate::polkit.
    #[serde(default)]
    pub(super) authentication: Option<PolkitPrompt>,
    /// Field name kept for cross-generation compatibility of consent state; only chorded
    /// lock-screen shutdown runs while locked.
    #[serde(default)]
    pub(super) shutdown: Option<ShutdownState>,
    /// None defaults to legacy Shut down; kept top-level so older generations preserve it in
    /// carried.
    #[serde(default)]
    pub(super) session_end_directive: Option<SessionDirective>,
    /// Monotonic transaction ID; 0 is reserved for none/legacy states (first attempt is 1).
    #[serde(default)]
    pub(super) next_shutdown_transaction: u64,
    /// Replacement generation cancels in-flight D-Bus negotiation on first wake rather than
    /// replaying consent.
    #[serde(default)]
    pub(super) cancel_restored_shutdown: Option<u64>,
    /// Automatic lock's monotonic deadline and inhibitor transition state.
    /// Optional to older generations: introducing automatic locking gives a
    /// live session one fresh full interval rather than locking it at reload.
    #[serde(default)]
    pub(super) idle_lock: IdleLock,
    /// The broker's last delivered wall-clock reading, shown as the bar
    /// clock. `None` only before the first tick of a fresh session.
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) clock: Option<WallClockTime>,
    /// FPS per display over the broker's last reported interval, keyed by stable display name;
    /// absent until the broker first reports on a display.
    pub(super) frame_rates: BTreeMap<String, u32>,
    /// The open display settings panel, if the tray opened one.
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) settings: Option<DisplaySettings>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) calendar: Option<Calendar>,
    #[serde(default)]
    pub(super) time_settings: Option<TimeSettings>,
    #[serde(default)]
    pub(super) calendar_focus: u8,
    #[serde(default)]
    pub(super) calendar_follows_today: bool,
    pub(super) warning_window: Option<WarningWindow>,
    /// Startup command the next SeedTerm may claim as editable text (command text is a
    /// generation-owned constant). Unknown commands from older generations or legacy one-bit
    /// package-intent fields drop to `None` across reload.
    #[serde(default, deserialize_with = "offered_terminal_command")]
    pub(super) pending_terminal_command: Option<TerminalCommand>,
    /// Editable startup line an app queued for the next SeedTerm launch (e.g. Task Manager's
    /// history-service installer); never auto-submitted—only the user's Enter key runs it.
    #[serde(default)]
    pub(super) pending_terminal_draft: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) window_menu: Option<WindowMenu>,
    /// Pending "Close all" queue in close order; because the desktop answers one broker action per
    /// round trip, keeping it in generation state lets draining finish across a reload.
    #[serde(default)]
    pub(super) closing: VecDeque<u64>,
    pub(super) desktop_menu: Option<DesktopMenu>,
    pub(super) bar_menu: Option<BarMenu>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) snip: Option<Snip>,
    /// Monotonic identity for the next broker-held desktop frame. Zero is
    /// reserved for no frame and for state written before this capability.
    #[serde(default)]
    pub(super) next_held_desktop_frame: u64,
    /// Desktop-side metadata for an active recording (stream ID and requested file);
    /// [`DesktopState::captures`] is the broker's source of truth for whether the stream is
    /// running.
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) recording: Option<Recording>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) recording_notice: Option<RecordingNotice>,
    /// The Print picture on its way into the Pictures folder, from the moment
    /// it was copied until its saver has ended. One at a time: the broker
    /// retains one held frame, and Print waits for this one to be written.
    #[serde(default)]
    pub(super) picture_save: Option<PictureSave>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) screenshot_popup: Option<ScreenshotPopup>,
    /// In-flight savers finalizing finished recording drafts, in start order; shutdown waits on
    /// these before exiting, and they answer the bar's "saved" status.
    #[serde(
        default,
        serialize_with = "serialize_recording_saves",
        deserialize_with = "deserialize_recording_saves"
    )]
    pub(super) recording_save: Vec<RecordingSave>,
    /// What the next recording this desktop starts is named by. Only ever
    /// counts up, so a stream the broker is still finishing can never be
    /// mistaken for a new one.
    pub(super) next_capture: u64,
    #[serde(default)]
    pub(super) next_background_job: u64,
    #[serde(default)]
    pub(super) dependency_scan_job: Option<u64>,
    #[serde(default)]
    pub(super) dependency_scan_after: u64,
    /// What only the scheduler knows about the automatic update checks: the
    /// warning collector says from it why their results went out of date.
    #[serde(default)]
    pub(super) update_checks: warnings::UpdateCheckFacts,
    /// Application/build pairs whose dormant investigation was successfully
    /// prepared in this session. A repeatedly crashing build gets one chat;
    /// new executable bytes get a fresh chance to be investigated.
    #[serde(default)]
    pub(super) reported_application_crashes: Vec<ApplicationCrashKey>,
    /// Mutator helpers currently preparing those investigations. Kept across
    /// a generation reload so an exit delivered afterwards is not orphaned or
    /// mistaken for a recording helper.
    #[serde(default)]
    pub(super) pending_application_crash_reports: Vec<PendingApplicationCrashReport>,
    /// The investigation of the appearance this desktop's automatic recovery
    /// abandoned, from the restore that recovered until its Mutator helper
    /// has ended. Kept across a generation reload for the same reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pending_appearance_crash_report: Option<PendingAppearanceCrashReport>,
    /// Active client-requested widget picker; its hierarchy and highlight region cross generation
    /// reloads while the broker-owned pick object and client surfaces stay alive.
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) widget_picker: Option<WidgetPicker>,
    /// In-flight trusted-harness UI inventory across shell and opt-in visible canonical windows;
    /// kept in generation state so hot reloads preserve pending queries.
    #[serde(default)]
    pub(super) ui_inventory: Option<PendingUiInventory>,
    #[serde(default)]
    pub(super) next_ui_inventory_query: u32,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) switcher: Option<Switcher>,
    #[serde(default)]
    pub(super) autoscroll: Option<Autoscroll>,
    /// The buttons whose release belongs to a scroll gesture: the press was
    /// the gesture's, so its release reaches nothing else, even once the
    /// gesture has ended.
    #[serde(default)]
    pub(super) autoscroll_releases: Vec<u32>,
    /// Left-to-right window ID order on bar strips; undragged windows append in ID growth order and
    /// drags only permute this list.
    pub(super) bar_order: Vec<u64>,
    /// bar_order stays a compatibility mirror of the active desktop's order.
    #[serde(default)]
    pub(super) desktops: VirtualDesktops,
    /// Per-display active desktop and per-window display mapping for independent switching; when
    /// omitted by older generations, every display shows the active desktop.
    #[serde(default)]
    pub(super) display_desktops: DisplayDesktops,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) bar_drag: Option<BarButtonDrag>,
    /// Stored rather than re-hit-tested because opening a chip shifts subsequent chips in the
    /// strip.
    pub(super) bar_open: Option<OpenChip>,
    /// The single window previewed while the pointer hovers a row in a bar chip's window list.
    pub(super) peek: Option<WindowPeek>,
    /// One pending/exposed destination for the current real native file drag.
    #[serde(default)]
    pub(super) task_drag_hover: Option<TaskDragHover>,
    /// The rectangle each maximized window goes back to, by window identifier.
    /// An entry lives exactly as long as the maximization that recorded it.
    pub(super) restored: BTreeMap<u64, Rect>,
    /// Windows maximized before fullscreening; restored to maximized rather than free rect on exit
    /// (xdg-shell).
    #[serde(default)]
    pub(super) refilled: BTreeSet<u64>,
    /// Non-default split positions for each desktop/work-area's halves and quarters; an entry lives
    /// only as long as a window stays snapped against the moved divider.
    #[serde(default)]
    pub(super) dividers: Vec<SlotDividers>,
    #[serde(default)]
    pub(super) keyboard_resize: Option<KeyboardResize>,
    /// The tiles resize mode began on, when its window is tiled. Escape puts
    /// them back.
    #[serde(default)]
    pub(super) keyboard_resize_tiles: Option<TileTree>,
    #[serde(default)]
    pub(super) tiles: Vec<TileTree>,
    /// Windows the person floated over a split desktop's tiles, or that no
    /// tile had room for when they opened.
    #[serde(default)]
    pub(super) floating: BTreeSet<u64>,
    /// Where each tiled window stood before it took a tile — its rectangle,
    /// whether it filled its work area, and the free rectangle it goes back
    /// to from there — all of which it gets back when it leaves the tiles.
    #[serde(default)]
    pub(super) tiled_from: BTreeMap<u64, TiledFrom>,
    #[serde(default)]
    pub(super) strips: Vec<ScrollStrip>,
    /// The width the scrolling column resize mode began on had. Escape gives
    /// it back.
    #[serde(default)]
    pub(super) keyboard_resize_width: Option<u32>,
    /// Windows that arrived unplaced and already received automatic placement (prevents re-placing;
    /// lives until window close). Desktop-launched windows already have rects and are never
    /// recorded here.
    #[serde(default)]
    pub(super) placed_windows: BTreeSet<u64>,
    /// None means all open windows are already decided (pre-rules migration won't rearrange them).
    #[serde(default)]
    pub(super) ruled_windows: Option<BTreeSet<u64>>,
    /// Active startup arrangement state (pending windows/launches, matched live windows, and
    /// data-watch shells); `None` when omitted by older generations means startup is past and
    /// nothing launches.
    #[serde(default)]
    pub(super) startup: Option<ArrangementSession>,
    /// Windows denied focus-stealing, marked on their bar item until their window family is
    /// focused; ordered oldest-to-newest so entering a desktop reaches the latest (also reads older
    /// unordered JSON).
    #[serde(default)]
    pub(super) attention_windows: Vec<u64>,
    /// Fixed-picture main windows already evaluated for fullscreen, preventing re-evaluation during
    /// the window's lifetime; if omitted by older generations, re-evaluated on next keyboard focus.
    #[serde(default)]
    pub(super) fixed_picture_fullscreen: BTreeSet<u64>,
    /// How long each window in `attention_windows` has been flashing its bar
    /// button, in microseconds. A window at `ATTENTION_FLASH_MICROS` has
    /// stopped flashing and stays lit until the person switches to it.
    #[serde(default)]
    pub(super) attention_flash: BTreeMap<u64, u64>,
    /// Launches this desktop made on behalf of the program in use, waiting
    /// for their windows so those may come to the front with the keyboard.
    #[serde(default)]
    pub(super) foreground_launches: Vec<ForegroundLaunch>,
    pub(super) volume: Option<VolumeNotice>,
    /// OSD notice for non-volume hardware keys (brightness, confirmed Caps Lock, pending mic mute);
    /// kept separate from `volume` for state compatibility, and setting either clears the other
    /// because they share one overlay.
    #[serde(default)]
    pub(super) feedback: Option<FeedbackNotice>,
    /// (state, keyboard_epoch); None before first key press to avoid showing a spurious startup
    /// overlay.
    #[serde(default)]
    pub(super) caps_lock: Option<(bool, u64)>,
    /// The open overflow menu of the bar's status group, if a press on the
    /// button that stands for a group too wide for its bar opened one.
    #[serde(default)]
    pub(super) status_menu: Option<StatusMenu>,
    /// Applications listening for the sections this desktop asks them to
    /// show, the sections it has asked for and not delivered, and the control
    /// applications it has started and not seen a window from.
    #[serde(default)]
    pub(super) activation: ApplicationActivation,
    /// Exact recipients of sections requested for already mapped windows.
    /// Top-level so an older generation can carry these through a reversal.
    #[serde(default)]
    pub(super) activation_section_targets: BTreeMap<String, DesktopApplicationInstance>,
    /// Active input-method composition state; written by input-method work and read by the bar's
    /// keyboard indicator (shows ordinary layout when None).
    #[serde(default)]
    pub(super) input_method: Option<InputMethodState>,
    /// The dictation helper's watch, the speech model's state as it last
    /// said, and the dictation under way. See `dictation.rs`.
    #[serde(default)]
    pub(super) dictation: DictationState,
    /// The Menu button's mark, floating under the pointer.
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) float: Option<SproutFloat>,
    /// Pointer growth step (0..=CURSOR_SIZE_STEPS) driven by movement speed; persisted across
    /// reloads instead of raw speed because speed uses this process's clock.
    pub(super) cursor_growth: u32,
    /// Portal sessions and consent survive generation reload with the exact approved source and
    /// trusted launch identity; #[serde(default)] only migrates pre-portal generations.
    #[serde(default)]
    pub(super) portal_policy_version: u32,
    /// Private retained accounting for direct-reply Trash workers, independent
    /// of public Request/session policy and preserved through safe reloads.
    #[serde(default)]
    pub(super) portal_trash: crate::portal_trash::State,
    #[serde(default)]
    pub(super) portal_sessions: Vec<PortalSession>,
    /// Exact streams whose controls were deliberately retired. The broker
    /// may still report them until their writer finishes. This carries only
    /// Stop intent across a reload, never consent to keep a stream running.
    #[serde(default)]
    pub(super) stopping_portal_captures: BTreeSet<u64>,
    #[serde(default)]
    pub(super) portal_pending: Vec<PortalPending>,
    /// Request-owned waiting metadata; preparing access begins only when visible.
    #[serde(default)]
    pub(super) portal_questions: Vec<WaitingPortalQuestion>,
    #[serde(default)]
    pub(super) portal_picker: Option<PortalPicker>,
    #[serde(default)]
    pub(super) portal_wallpaper: Option<super::portal_wallpaper::PortalWallpaper>,
    pub(super) portal_color: Option<PortalColorRequest>,
    #[serde(default)]
    pub(super) portal_screenshots: Vec<PortalScreenshotApproval>,
    /// Pending standard file question; stores only the request and answering ticket across
    /// generation reloads while the ordinary chooser window keeps browsing.
    #[serde(default)]
    pub(super) portal_file_chooser: Option<PortalFileChooser>,
    /// Launches that claimed a file question which was withdrawn before their
    /// window reached the desktop. Their window is asked to go when it
    /// arrives; a launch is forgotten when that is done or when it ends.
    #[serde(default)]
    pub(super) portal_withdrawn_question_windows: Vec<DesktopApplicationInstance>,
    /// Bounded replay receipts kept until each producing chooser launch exits so late Status/Submit
    /// retries still receive accepted without keeping portal_file_chooser open.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) portal_file_selection_receipts: Vec<AcceptedFileSelection>,
    #[serde(default)]
    pub(super) portal_print: Option<PrintDialog>,
    #[serde(default)]
    pub(super) portal_print_completions: Vec<PrintCompletion>,
    /// Accepted selections awaiting document mediation and one final
    /// generation-side liveness check. They draw nothing and grant nothing by
    /// themselves, but remain revocable portal work across a safe reload.
    #[serde(default)]
    pub(super) portal_file_completions: Vec<PortalFileCompletion>,
    /// Pointer buttons whose presses were consumed by interactive portal UI.
    /// This intentionally outlives the surface: a Cancel or Print press can
    /// close the dialog before its matching release arrives.
    #[serde(default)]
    pub(super) portal_pointer_buttons: BTreeSet<u32>,
    /// Recent application notifications and the transient popups still
    /// standing for them. Older generations wrote neither field, which means
    /// the session had no notification history to migrate.
    #[serde(default)]
    pub(super) notifications: NotificationState,
    #[serde(default)]
    pub(super) low_space: crate::low_space::Warnings,
    /// Accepted own-job identities and attention episodes survive hot reload.
    #[serde(default)]
    pub(super) printing_attention: crate::printing_attention::Ledger,
    /// Authenticated metadata stays beside the strict archive records, so an
    /// older generation can carry it through a rollback.
    #[serde(default)]
    pub(super) notification_policy: NotificationPolicyState,
    /// Reloaded metadata carries no runtime source or action approval.
    #[serde(default)]
    pub(super) portal_notifications: crate::notification_portal::lifetime::RetainedNotifications,
    /// Serialized state grants no stream or source approval; only the broker restores connections.
    #[serde(default)]
    pub(super) portal_notification_watches:
        Vec<super::portal_notification_service::NotificationWatch>,
    /// Owned source preparations are released on every terminal path, including
    /// replacement of this generation while its reader is still working.
    #[serde(default)]
    pub(super) portal_notification_leases:
        Vec<seeddesk_core::desktop_protocol::ExecutableRequestId>,
    /// Metadata only; broker restoration and fresh source preparation are required before becoming
    /// live.
    #[serde(default)]
    pub(super) dynamic_launcher_service: Option<super::dynamic_launcher_service::Snapshot>,
    #[serde(default)]
    pub(super) notification_center: Option<NotificationCenter>,
    /// The screen reader supervisor's standing watch on this desktop, while
    /// one is connected. The broker keeps its socket across a reload, so the
    /// desktop that replaces this one still holds it.
    #[serde(default)]
    pub(super) screen_reader_watch: Option<u64>,
    /// Clock ticks until the screen reader may be started again.
    #[serde(default)]
    pub(super) screen_reader_wait: u32,
    /// Where the keyboard ring stands, while it has the keyboard.
    #[serde(default)]
    pub(super) shell_focus: Option<ShellFocus>,
    /// Unknown top-level fields from other generations, preserved across reloads and rollbacks.
    #[serde(flatten)]
    pub(super) carried: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingUiInventory {
    pub(super) request: u64,
    pub(super) sources_total: usize,
    pub(super) sources_complete: bool,
    pub(super) remaining_micros: u64,
    pub(super) windows: Vec<PendingUiInventoryWindow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingUiInventoryWindow {
    pub(super) window: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) query: Option<u32>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) reply: Option<WidgetInventoryProviderReply>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ApplicationCrashKey {
    pub(super) application_id: String,
    pub(super) build_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingAppearanceCrashReport {
    /// The helper running now, or none until the first desktop event after
    /// the recovering restore has asked the broker to start one.
    pub(super) job: Option<u64>,
    /// The exact encoded request every attempt is started with.
    pub(super) request: String,
    /// The identity of the notification that reports how preparation ended.
    pub(super) notification: String,
    /// How many helpers this report has started, the running one included.
    pub(super) attempts: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingApplicationCrashReport {
    pub(super) job: u64,
    pub(super) key: ApplicationCrashKey,
    pub(super) incident_id: String,
    /// The exact request the helper was started with, kept so a helper that
    /// ran out of time can be asked again. A report pending since before this
    /// was kept has none and is not asked again.
    #[serde(default)]
    pub(super) request: Option<String>,
    /// How many helpers this report has started, the running one included.
    #[serde(default)]
    pub(super) attempts: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RemotePortalSession {
    pub(super) devices: Option<u32>,
    pub(super) input: Option<u64>,
    pub(super) connected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PortalSession {
    #[serde(default)]
    pub(super) remote: Option<RemotePortalSession>,
    pub(super) handle: String,
    pub(super) application_id: String,
    pub(super) application_instance: DesktopApplicationInstance,
    #[serde(default)]
    pub(super) selection: Option<PortalSelection>,
    pub(super) start_attempted: bool,
    #[serde(default)]
    pub(super) approved: Option<PortalApproval>,
    #[serde(default)]
    pub(super) capture: Option<u64>,
    #[serde(default)]
    pub(super) additional_approvals: Vec<PortalApproval>,
    #[serde(default)]
    pub(super) additional_captures: BTreeSet<u64>,
    /// Set when a ScreenCast selection asked to be remembered until revoked.
    #[serde(default)]
    pub(super) persistence: Option<PortalPersistence>,
}

impl PortalSession {
    pub(super) fn approvals(&self) -> impl Iterator<Item = &PortalApproval> {
        self.approved.iter().chain(&self.additional_approvals)
    }

    pub(super) fn running_captures(&self) -> impl Iterator<Item = u64> + '_ {
        self.capture
            .into_iter()
            .chain(self.additional_captures.iter().copied())
    }

    pub(super) fn has_capture(&self, capture: u64) -> bool {
        self.running_captures().any(|id| id == capture)
            || self.approvals().any(|approval| approval.capture == capture)
    }

    pub(super) fn capture_ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.approvals()
            .map(|approval| approval.capture)
            .chain(self.running_captures())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PortalSelection {
    #[serde(default)]
    pub(super) multiple: bool,
    pub(super) source_types: u32,
    pub(super) cursor_mode: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PortalApproval {
    pub(super) capture: u64,
    pub(super) source: DesktopCaptureSource,
    pub(super) cursor_mode: DesktopCaptureCursorMode,
    pub(super) scale_percent: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PortalPending {
    pub(super) broker_request: u64,
    pub(super) request_handle: String,
    pub(super) application_id: String,
    pub(super) application_instance: DesktopApplicationInstance,
    pub(super) kind: PortalPendingKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PortalScreenshotApproval {
    pub(super) request_handle: String,
    pub(super) application_id: String,
    pub(super) application_instance: DesktopApplicationInstance,
    pub(super) approval: PortalApproval,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum PortalPendingKind {
    BeginStream {
        session_handle: String,
        capture: u64,
    },
    WriteScreenshot {
        capture: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PortalPicker {
    pub(super) broker_request: u64,
    pub(super) request_handle: String,
    pub(super) application_id: String,
    pub(super) application_instance: DesktopApplicationInstance,
    /// Kernel-read caller identity from the broker; needed because application_id is deliberately
    /// generic when the broker omits a launch name. None only in pre-field state (omits the origin
    /// line).
    #[serde(default)]
    pub(super) origin: Option<DesktopServiceOrigin>,
    pub(super) purpose: PortalPickerPurpose,
    pub(super) allowed_types: u32,
    pub(super) cursor_mode: u32,
    #[serde(default)]
    pub(super) first_source: usize,
    #[serde(default)]
    pub(super) selected: Option<PortalSourceChoice>,
    #[serde(default)]
    pub(super) additional_selected: Vec<PortalSourceChoice>,
    /// The installed program a **Share and remember** answer remembers.
    #[serde(default)]
    pub(super) remember: Option<String>,
}

/// Authority state for a pending file question (requester, answering ticket/window, and reply
/// target); all UI lives in the File Explorer window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PortalFileChooser {
    pub(super) broker_request: u64,
    #[serde(default)]
    pub(super) places_watcher: Option<u64>,
    #[serde(default)]
    pub(super) places_reconcile: bool,
    pub(super) request_handle: String,
    pub(super) application_id: String,
    pub(super) application_instance: DesktopApplicationInstance,
    pub(super) origin: DesktopServiceOrigin,
    pub(super) parent_window: Option<u64>,
    pub(super) request: portal::FileChooserRequest,
    /// Exact absolute Unix path bytes; never a lossy displayed spelling.
    pub(super) directory: Vec<u8>,
    /// The secret this desktop put in the chooser launch's environment. Only
    /// that one process was given it, so presenting it back over the
    /// authenticated relay is what proves a caller is that window.
    pub(super) ticket: String,
    /// The launch that claimed the ticket, once one has. Until then the
    /// window is still starting; afterwards nothing else may answer, and the
    /// request is retired when that exact launch ends.
    pub(super) window: Option<DesktopApplicationInstance>,
    /// Microsecond timeout for a launch to claim the ticket so a crashed or missing chooser does
    /// not hang the caller or block future questions; ignored once claimed.
    #[serde(default)]
    pub(super) claim_wait_micros: u64,
    /// Boot-monotonic timestamp of last charge; excludes pre-question wake time across reloads.
    #[serde(default)]
    pub(super) claim_measured_micros: Option<u64>,
    /// Who awaits the answer and its reply format; omitted when Portal so older desktop generations
    /// without Mutator/app askers can still take over portal questions.
    #[serde(default, skip_serializing_if = "FileQuestionAsker::is_portal")]
    pub(super) asker: FileQuestionAsker,
    /// App-provided non-filesystem item lists (e.g., Notepad saved files) selectable as answers;
    /// omitted when empty so older generations can take over questions they understand.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) places: Vec<FileQuestionPlace>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(super) place_source_key: String,
    /// Existing-object receipt requests retain the chooser until its consumer
    /// owns every opened file. This is the exact producer's pending request.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) selection_receipts: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) acquiring: Option<u64>,
    /// The consumer opened every object; its reply waits for a subsequent
    /// confirmation from the producer while the original files remain held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) confirming: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) place_sources: Vec<FileQuestionPlaceSource>,
    /// Only a helper which negotiated the new policy may receive paged replies.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) paged_selection: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) transfer: Option<FileSelectionTransfer>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) selection_waiter: bool,
    /// Confined program pick check (chooser_walk): holds the selection on receipts route, or just
    /// presence on paged route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pick_check: Option<PickCheck>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FileQuestionPlaceSource {
    pub(super) place: usize,
    pub(super) status: Option<String>,
    pub(super) retry: bool,
    pub(super) busy: bool,
    pub(super) revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct FileSelectionTransfer {
    pub(super) id: String,
    pub(super) phase: FileSelectionPhase,
    #[serde(default)]
    pub(super) status_request: Option<u64>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum FileSelectionPhase {
    Receiving,
    Submitted,
    Accepted,
    Refused { reason: String },
}

/// Replay receipt for an accepted paged file selection; detached from
/// GenerationState::portal_file_chooser so the chooser retires immediately while File Explorer
/// exits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AcceptedFileSelection {
    pub(super) ticket: String,
    pub(super) window: DesktopApplicationInstance,
    pub(super) transfer: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FileQuestionPlace {
    pub(super) label: String,
    pub(super) when_empty: String,
    pub(super) items: Vec<FileQuestionItem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FileQuestionItem {
    pub(super) id: String,
    pub(super) label: String,
    pub(super) detail: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum FileQuestionAsker {
    /// This generation asks for one SDR ICC file through the same authenticated picker.
    DisplayColor,
    /// A program, through the desktop portal, which is answered in the
    /// portal's own policy reply.
    #[default]
    Portal,
    /// The Mutator, asking where to save a backup of its conversations over
    /// its own desktop service, which is answered in that service's reply.
    Mutator,
    /// SeedDesk app Open/Save As over the file question service (answered in its reply); no
    /// SeedDesk app draws a file chooser of its own.
    Application,
}

impl FileQuestionAsker {
    pub(super) fn is_portal(&self) -> bool {
        *self == Self::Portal
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PortalFileCompletion {
    pub(super) request_handle: String,
    pub(super) application_id: String,
    pub(super) application_instance: DesktopApplicationInstance,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "purpose", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum PortalPickerPurpose {
    ScreenCast { session_handle: String },
    RemoteDesktop { session_handle: String },
    Screenshot,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum PortalSourceChoice {
    Monitor { display: String },
    Window { window: u64 },
}

#[derive(Clone)]
pub(super) struct PortalPickerCard {
    pub(super) rectangle: Rect,
    pub(super) preview: Rect,
    pub(super) choice: PortalSourceChoice,
    pub(super) label: String,
    pub(super) available: bool,
}

#[derive(Clone)]
pub(super) struct PortalPickerLayout {
    pub(super) output: usize,
    pub(super) panel: Rect,
    pub(super) cards: Vec<PortalPickerCard>,
    pub(super) first_source: usize,
    pub(super) source_count: usize,
    pub(super) cancel: Rect,
    pub(super) confirm: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PolkitPrompt {
    /// Legacy recipient field from when keyring prompts shared this struct; read so in-flight
    /// prompts survive reload from older generations, never written.
    #[serde(default, rename = "recipient", skip_serializing)]
    pub(super) retired_recipient: RetiredRecipient,
    pub(super) broker_request: u64,
    pub(super) conversation: u64,
    #[serde(default)]
    pub(super) credential_revision: u64,
    #[serde(default)]
    pub(super) info_only: bool,
    #[serde(default)]
    pub(super) factor_error: bool,
    #[serde(default)]
    pub(super) paste_error: Option<String>,
    pub(super) application_id: String,
    pub(super) application_instance: DesktopApplicationInstance,
    pub(super) origin: DesktopServiceOrigin,
    pub(super) action: String,
    pub(super) account: String,
    pub(super) prompt: String,
    pub(super) notes: Vec<String>,
    pub(super) output: usize,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) restore_focus: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct RetiredRecipient;

impl<'de> Deserialize<'de> for RetiredRecipient {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        serde::de::IgnoredAny::deserialize(deserializer).map(|_| Self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PolkitPromptLayout {
    pub(super) panel: Rect,
    /// The masked credential field. An instruction-only step draws its cue
    /// across this field and `paste` instead, so a step that asks to type
    /// next finds every control where the previous one left it.
    pub(super) field: Rect,
    /// The Paste button beside the field, reserved in every step.
    pub(super) paste: Rect,
    /// The line under the field kept for what Paste is doing or why it
    /// failed, reserved so neither moves a control when it appears.
    pub(super) status: Rect,
    pub(super) cancel: Rect,
    pub(super) authenticate: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PortalIndicatorRow {
    pub(super) rectangle: Rect,
    pub(super) stop: Rect,
    pub(super) capture: u64,
    pub(super) label: String,
    pub(super) share: PortalIndicatorShare,
    pub(super) output: PortalIndicatorOutput,
    pub(super) available: bool,
}

impl GenerationState {
    /// Whether the lock screen stands over the desktop. Everything the desktop
    /// otherwise offers — its bar, its menus, its windows, its shortcuts —
    /// asks this and does nothing while it is true.
    pub(super) fn locked(&self) -> bool {
        self.lock.is_some()
    }

    pub(super) fn has_portal_work(&self) -> bool {
        self.resource_open.active()
            || !self.portal_sessions.is_empty()
            || !self.portal_pending.is_empty()
            || !self.portal_questions.is_empty()
            || self.portal_picker.is_some()
            || self.portal_wallpaper.is_some()
            || self.portal_color.is_some()
            || !self.portal_screenshots.is_empty()
            || self.portal_file_chooser.is_some()
            || self.portal_print.is_some()
            || !self.portal_print_completions.is_empty()
            || !self.portal_file_completions.is_empty()
    }
}

/// In-session notification archive invariants: newest record first, only keys in popups draw
/// transiently, and app timeouts end actionability without erasing history (only user
/// close/dismiss/clear erases).
pub(super) const MAX_NOTIFICATION_HISTORY: usize = 32;
pub(super) const MAX_NOTIFICATION_POPUPS: usize = 3;

/// In-process CoW Rc wrapper around notification history so cloning GenerationState shares bounded
/// text/icons and copies on mutation; #[serde(transparent)] keeps the reload JSON shape unchanged.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct NotificationState(Rc<NotificationStateData>);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NotificationStateData {
    pub(super) items: Vec<NotificationRecord>,
    pub(super) popups: Vec<notifications::NotificationKey>,
    /// Monotonic publication identity survives generation migration. The
    /// process-local binding to a live popup does not: history never replays.
    #[serde(default)]
    pub(super) arrival_sequence: u64,
}

impl std::ops::Deref for NotificationState {
    type Target = NotificationStateData;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for NotificationState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        Rc::make_mut(&mut self.0)
    }
}

/// Producer owns routing; a bus-shaped key alone never grants authority to act on a removable
/// device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum LowSpaceNoticeScope {
    Home,
    State,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum NotificationOrigin {
    #[default]
    External,
    /// revision fences replacement and withdrawal; neither this tag nor content grants rights.
    Portal {
        revision: u64,
    },
    RemovableArrival {
        arrival: seeddesk_core::removable_devices_protocol::Arrival,
    },
    RemovableAnswer {
        notice: seeddesk_core::removable_devices_protocol::NoticeIdentity,
    },
    RemovableRemoval {
        notice: seeddesk_core::removable_devices_protocol::NoticeIdentity,
        plan: seeddesk_core::removable_devices_protocol::RemovalPlan,
        scope: seeddesk_core::removable_devices_protocol::RemovalScope,
    },
    RemovableMessage {
        creation: String,
    },
    ShellMessage {
        creation: String,
    },
    LowSpace {
        creation: String,
        scope: LowSpaceNoticeScope,
        directory: Vec<u8>,
        device: u64,
    },
    PrintJob {
        creation: String,
        destination: String,
        job: u32,
    },
    /// A Print picture that was just saved. The path is the file the saver
    /// named; Edit and Show in folder act on it and nothing else.
    Screenshot {
        creation: String,
        path: Vec<u8>,
    },
    /// The one invitation to unlock with a fingerprint, offered when this
    /// computer's reader holds none of the account's fingers.
    FingerprintInvitation {
        creation: String,
    },
}

impl NotificationOrigin {
    pub(super) fn replaces(&self, previous: &Self) -> bool {
        match (self, previous) {
            (Self::External, Self::External) => true,
            (Self::Portal { revision }, Self::Portal { revision: old }) => revision > old,
            (Self::RemovableArrival { arrival }, Self::RemovableArrival { arrival: old }) => {
                arrival == old
            }
            (Self::RemovableAnswer { notice }, Self::RemovableArrival { arrival }) => {
                *notice == arrival.identity()
            }
            (Self::RemovableAnswer { notice }, Self::RemovableAnswer { notice: old }) => {
                notice == old
            }
            (Self::RemovableAnswer { notice }, Self::RemovableRemoval { notice: old, .. })
            | (Self::RemovableRemoval { notice, .. }, Self::RemovableAnswer { notice: old })
            | (Self::RemovableRemoval { notice, .. }, Self::RemovableRemoval { notice: old, .. }) => {
                notice == old
            }
            (Self::RemovableRemoval { notice, .. }, Self::RemovableArrival { arrival }) => {
                *notice == arrival.identity()
            }
            (Self::RemovableMessage { creation }, Self::RemovableMessage { creation: old }) => {
                creation == old
            }
            (Self::ShellMessage { creation }, Self::ShellMessage { creation: old }) => {
                creation == old
            }
            (
                Self::LowSpace {
                    creation,
                    scope,
                    directory,
                    device,
                },
                Self::LowSpace {
                    creation: old,
                    scope: old_scope,
                    directory: old_directory,
                    device: old_device,
                },
            ) => {
                creation == old
                    && scope == old_scope
                    && directory == old_directory
                    && device == old_device
            }
            (
                Self::PrintJob {
                    creation,
                    destination,
                    job,
                },
                Self::PrintJob {
                    creation: old,
                    destination: old_destination,
                    job: old_job,
                },
            ) => creation == old && destination == old_destination && job == old_job,
            (
                Self::Screenshot { creation, path },
                Self::Screenshot {
                    creation: old,
                    path: old_path,
                },
            ) => creation == old && path == old_path,
            (
                Self::FingerprintInvitation { creation },
                Self::FingerprintInvitation { creation: old },
            ) => creation == old,
            _ => false,
        }
    }

    pub(super) fn valid_for(&self, notification: &notifications::PublishedNotification) -> bool {
        use seeddesk_core::removable_devices_protocol as wire;
        let key = &notification.key;
        let matches_notice = |notice: &wire::NoticeIdentity| {
            notice.validate().is_ok()
                && key.instance == notice.drive.service
                && key.id == notice.notice
        };
        let matches_creation = |creation: &str| {
            uuid::Uuid::parse_str(creation)
                .is_ok_and(|id| !id.is_nil() && id.simple().to_string() == creation)
                && key.instance == creation
                && key.id == 1
        };
        let inspect = notification.actions.len() == 1
            && notification
                .actions
                .first()
                .is_some_and(|action| action.key == "inspect" && action.label == "Inspect");
        match self {
            Self::External => true,
            Self::Portal { revision } => {
                *revision != 0
                    && key.id != 0
                    && uuid::Uuid::parse_str(&key.instance)
                        .is_ok_and(|id| !id.is_nil() && id.simple().to_string() == key.instance)
            }
            Self::RemovableArrival { arrival } => {
                let (_, _, actions) = crate::removable_media::notice_text(arrival);
                matches_notice(&arrival.identity())
                    && notification.actions.len() == actions.len()
                    && notification
                        .actions
                        .iter()
                        .zip(actions)
                        .all(|(actual, expected)| {
                            actual.key == expected.0 && actual.label == expected.1
                        })
                    && arrival.volume.as_ref().is_none_or(|volume| {
                        volume.validate().is_ok() && volume.service == arrival.drive.service
                    })
            }
            Self::RemovableAnswer { notice } => {
                matches_notice(notice)
                    && (notification.actions.is_empty()
                        || (notification.actions.len() == 1
                            && notification.actions[0].key == "review_changes"
                            && notification.actions[0].label == "Review Changes"))
            }
            Self::RemovableRemoval {
                notice,
                plan,
                scope,
            } => {
                let actions = crate::removable_media::removal_actions(plan);
                matches_notice(notice)
                    && plan.drive == notice.drive
                    && scope.drive == notice.drive
                    && scope.action == plan.action
                    && scope.validate().is_ok()
                    && notification.actions.len() == actions.len()
                    && notification
                        .actions
                        .iter()
                        .zip(actions)
                        .all(|(actual, expected)| {
                            actual.key == expected.0 && actual.label == expected.1
                        })
            }
            Self::RemovableMessage { creation } => {
                wire::valid_service(creation)
                    && key.instance == *creation
                    && key.id == 1
                    && notification.actions.is_empty()
            }
            Self::ShellMessage { creation } => {
                uuid::Uuid::parse_str(creation)
                    .is_ok_and(|id| !id.is_nil() && id.simple().to_string() == *creation)
                    && key.instance == *creation
                    && key.id == 1
                    && notification.actions.is_empty()
            }
            Self::LowSpace {
                creation,
                directory,
                ..
            } => {
                matches_creation(creation)
                    && Path::new(OsStr::from_bytes(directory)).is_absolute()
                    && !directory.contains(&0)
                    && inspect
            }
            Self::PrintJob {
                creation,
                destination,
                job,
            } => {
                matches_creation(creation)
                    && seeddesk_printing::valid_name(destination)
                    && *job > 0
                    && inspect
            }
            Self::Screenshot { creation, path } => {
                matches_creation(creation)
                    && valid_screenshot_path(path)
                    && notification
                        .actions
                        .iter()
                        .map(|action| action.key.as_str())
                        .eq(SCREENSHOT_NOTICE_ACTIONS)
            }
            Self::FingerprintInvitation { creation } => {
                matches_creation(creation)
                    && notification.actions.len() == 1
                    && notification.actions[0].key == FINGERPRINT_SET_UP_ACTION
                    && notification.actions[0].label == FINGERPRINT_SET_UP_LABEL
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NotificationRecord {
    pub(super) notification: notifications::PublishedNotification,
    pub(super) origin: NotificationOrigin,
    pub(super) unread: bool,
    pub(super) active: bool,
    /// The output selected when a fresh notification arrived. An index that a
    /// later hotplug invalidates is repaired to the current fallback before it
    /// is drawn.
    pub(super) output: usize,
    /// The last broker-supplied civil time when this was freshly published.
    /// None only before the session's first clock event.
    pub(super) arrived: Option<WallClockTime>,
}

impl NotificationRecord {
    pub(super) fn application_owned(&self) -> bool {
        self.external() || matches!(self.origin, NotificationOrigin::Portal { .. })
    }

    pub(super) fn external(&self) -> bool {
        matches!(self.origin, NotificationOrigin::External)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NotificationCenter {
    pub(super) output: usize,
    pub(super) selected: usize,
    pub(super) first: usize,
}

impl NotificationState {
    pub(super) fn valid(&self) -> bool {
        if self.items.len() > MAX_NOTIFICATION_HISTORY
            || self.popups.len() > MAX_NOTIFICATION_POPUPS
            || self.items.iter().any(|record| {
                !record.notification.is_valid() || !record.origin.valid_for(&record.notification)
            })
        {
            return false;
        }
        let keys = self
            .items
            .iter()
            .map(|record| record.notification.key.clone())
            .collect::<BTreeSet<_>>();
        keys.len() == self.items.len()
            && self.popups.iter().collect::<BTreeSet<_>>().len() == self.popups.len()
            && self.popups.iter().all(|key| keys.contains(key))
            && self.popups.iter().all(|key| {
                self.items
                    .iter()
                    .any(|record| &record.notification.key == key && record.active && record.unread)
            })
    }

    /// Folds an event into history, returning displaced active IDs for the caller to retire after
    /// the serialized update.
    pub(super) fn accept(
        &mut self,
        event: notifications::NotificationEvent,
        output: usize,
        arrived: Option<WallClockTime>,
        popup_suppressed: bool,
        do_not_disturb: bool,
        center_open: bool,
    ) -> Vec<notifications::NotificationKey> {
        self.accept_from(
            (event, NotificationOrigin::External),
            output,
            arrived,
            popup_suppressed,
            do_not_disturb,
            center_open,
        )
    }

    /// Only an actual generation producer supplies this retained origin.
    pub(super) fn accept_owned(
        &mut self,
        publication: (notifications::PublishedNotification, NotificationOrigin),
        output: usize,
        arrived: Option<WallClockTime>,
        popup_suppressed: bool,
        do_not_disturb: bool,
        center_open: bool,
    ) -> Vec<notifications::NotificationKey> {
        let (notification, origin) = publication;
        if matches!(origin, NotificationOrigin::External)
            || !origin.valid_for(&notification)
            || !notification.is_valid()
        {
            return Vec::new();
        }
        self.accept_from(
            (
                notifications::NotificationEvent::Notify {
                    notification,
                    fresh: true,
                },
                origin,
            ),
            output,
            arrived,
            popup_suppressed,
            do_not_disturb,
            center_open,
        )
    }

    fn accept_from(
        &mut self,
        publication: (notifications::NotificationEvent, NotificationOrigin),
        output: usize,
        arrived: Option<WallClockTime>,
        popup_suppressed: bool,
        do_not_disturb: bool,
        center_open: bool,
    ) -> Vec<notifications::NotificationKey> {
        let (event, origin) = publication;
        match event {
            notifications::NotificationEvent::Notify {
                notification,
                fresh,
            } => {
                let existing = self
                    .items
                    .iter()
                    .position(|record| record.notification.key == notification.key);
                if matches!(origin, NotificationOrigin::External)
                    && existing.is_some_and(|index| !self.items[index].external())
                {
                    return Vec::new();
                }
                // Keys are presentation addresses only; prevent reviving answered arrivals or
                // hijacking across producers.
                if existing.is_some_and(|index| !origin.replaces(&self.items[index].origin)) {
                    return Vec::new();
                }
                let old = existing.map(|index| self.items.remove(index));
                let mut record = old.clone().unwrap_or_else(|| NotificationRecord {
                    notification: notification.clone(),
                    origin: origin.clone(),
                    unread: false,
                    active: true,
                    output,
                    arrived,
                });
                record.notification = notification;
                record.origin = origin;
                record.active = true;
                if fresh {
                    record.unread = !center_open;
                    record.output = output;
                    record.arrived = arrived;
                    self.popups.retain(|key| key != &record.notification.key);
                    if !popup_suppressed && !do_not_disturb && !center_open {
                        let event = if record.notification.urgency >= 2 {
                            crate::cue::Event::Warning
                        } else if matches!(
                            record.origin,
                            NotificationOrigin::RemovableArrival { .. }
                        ) {
                            crate::cue::Event::DeviceConnected
                        } else {
                            crate::cue::Event::Notification
                        };
                        // Screenshot notices skip the notification sound to avoid duplicating the
                        // shutter cue.
                        let sounded =
                            matches!(record.origin, NotificationOrigin::Screenshot { .. });
                        if !sounded && !play_personality_sound(event) {
                            crate::cue::play_event(event);
                        }
                        if event == crate::cue::Event::DeviceConnected {
                            react_to(Happening::DeviceConnected, None);
                        }
                        self.popups.insert(0, record.notification.key.clone());
                        self.popups.truncate(MAX_NOTIFICATION_POPUPS);
                    }
                    let popup = !popup_suppressed && !do_not_disturb && !center_open;
                    if popup {
                        self.arrival_sequence = self.arrival_sequence.saturating_add(1);
                    }
                    remember_notification_arrival(
                        &record.notification,
                        popup.then_some(self.arrival_sequence),
                        &self.popups,
                    );
                    self.items.insert(0, record);
                } else if let Some(index) = existing {
                    let insertion = index.min(self.items.len());
                    self.items.insert(insertion, record);
                } else {
                    // IDs arriving while no host listened are kept unread (unless center is open)
                    // without replaying as popups.
                    record.unread = !center_open;
                    self.items.insert(0, record);
                }
            }
            notifications::NotificationEvent::Closed { key, .. } => {
                if self
                    .items
                    .iter()
                    .any(|record| record.notification.key == key && !record.external())
                {
                    return Vec::new();
                }
                self.popups.retain(|popup| popup != &key);
                if let Some(record) = self
                    .items
                    .iter_mut()
                    .find(|record| record.notification.key == key)
                {
                    record.active = false;
                }
            }
            notifications::NotificationEvent::ActiveKeys { instance, ids } => {
                let withdrawn = self
                    .items
                    .iter()
                    .filter(|record| {
                        record.external()
                            && record.notification.key.instance == instance
                            && !ids.contains(&record.notification.key.id)
                    })
                    .map(|record| record.notification.key.clone())
                    .collect::<BTreeSet<_>>();
                self.popups.retain(|popup| !withdrawn.contains(popup));
                for record in &mut self.items {
                    if withdrawn.contains(&record.notification.key) {
                        record.active = false;
                    }
                }
            }
            notifications::NotificationEvent::InstanceGone { instance } => {
                let external = self
                    .items
                    .iter()
                    .filter(|record| {
                        record.external() && record.notification.key.instance == instance
                    })
                    .map(|record| record.notification.key.clone())
                    .collect::<BTreeSet<_>>();
                self.popups.retain(|popup| !external.contains(popup));
                for record in &mut self.items {
                    if external.contains(&record.notification.key) {
                        record.active = false;
                    }
                }
            }
        }
        let mut retired = Vec::new();
        while self.items.len() > MAX_NOTIFICATION_HISTORY {
            if let Some(record) = self.items.pop() {
                self.popups.retain(|key| key != &record.notification.key);
                if record.active && record.external() {
                    retired.push(record.notification.key);
                }
            }
        }
        retired
    }

    pub(super) fn unread(&self) -> usize {
        self.items.iter().filter(|record| record.unread).count()
    }

    #[cfg(test)]
    pub(super) fn mark_read(&mut self) {
        for record in &mut self.items {
            record.unread = false;
        }
        self.popups.clear();
    }

    pub(super) fn remove(&mut self, index: usize) -> Option<NotificationRecord> {
        let record = (index < self.items.len()).then(|| self.items.remove(index))?;
        self.popups.retain(|key| key != &record.notification.key);
        Some(record)
    }
}

pub(super) const FINGERPRINT_SET_UP_ACTION: &str = "set_up";
pub(super) const FINGERPRINT_SET_UP_LABEL: &str = "Set up";

/// Characters live in process-local LOCK_SECRET; only typed length is serialized here so secrets
/// never cross reloads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Lock {
    /// Character/dot count in the lock field; settle_lock keeps it equal to LOCK_SECRET so a
    /// generation reload resets to empty instead of drawing phantom dots.
    pub(super) typed: usize,
    /// What the next attempt will be called. Only ever counts up, so an answer
    /// that arrives after the screen has moved on names an attempt that is
    /// over and is discarded rather than mistaken for the current one.
    pub(super) attempt: u64,
    /// The attempt the broker is checking right now, if one is out.
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) checking: Option<u64>,
    /// Result message of the last finished attempt; kept until the next passphrase submission (not
    /// cleared on keystroke) so an active cooldown keeps showing its reason.
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) answer: Option<LockAnswer>,
    /// How long the screen must wait before it may offer another passphrase.
    /// Counted down by the wake-ups the state asks for, so the person waiting
    /// watches a number fall rather than guessing when to try again.
    pub(super) cooldown_micros: u64,
    /// Window that held keyboard focus before locking so unlock restores it; silently skipped if
    /// that window closed or was hidden in the meantime.
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) restore_focus: Option<u64>,
    /// UI state for the lock-screen forecast card (forecast data itself is read from disk); keeps
    /// rename = "weather" and #[serde(default)] for bidirectional generation-reload compatibility.
    #[serde(default, rename = "weather")]
    pub(super) forecast: LockForecastView,
    /// Remaining settle delay (microseconds) before the Switch user button accepts clicks; defaults
    /// to 0 (already settled) when migrating from older generations.
    #[serde(default)]
    pub(super) switch_user_settle_micros: u64,
    #[serde(default)]
    pub(super) keyboard_settle_micros: u64,
    #[serde(default)]
    pub(super) keyboard_open: bool,
    #[serde(default)]
    pub(super) keyboard_selected: usize,
    /// State for independent fingerprint and security-key auth transactions beside the password
    /// field; defaults in older generations to password-only until device activity.
    #[serde(default)]
    pub(super) devices: LockDevices,
}

/// Bookkeeping for lock-screen device auth (in-flight attempt IDs and eligibility); live module
/// prompt state stays in-process like the password conversation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LockDevices {
    /// Device attempt IDs live in a separate numeric space well above password attempts so they
    /// never collide.
    #[serde(default)]
    pub(super) next_attempt: u64,
    /// Wakes resting devices on user/hardware activity; timed-out devices never auto-restart on a
    /// timer.
    #[serde(default)]
    pub(super) armed: bool,
    #[serde(default)]
    pub(super) fingerprint: LockDevice,
    #[serde(default)]
    pub(super) security_key: LockDevice,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LockDevice {
    /// The attempt the broker is running for this device, if one is out.
    #[serde(default, deserialize_with = "Option::deserialize")]
    pub(super) checking: Option<u64>,
    /// Whether the running attempt's module has said it is waiting, which is
    /// what lets the line under the field mention the device at all.
    #[serde(default)]
    pub(super) listening: bool,
    /// Ended immediately (no policy/module/device); stays set until a keyboard-class device arrives
    /// or relock.
    #[serde(default)]
    pub(super) absent: bool,
    /// The device was refused, and is not asked again until the next lock; the
    /// password and the other device still unlock. Retiring the refused device
    /// until then is what stops a reader being worn down one scan at a time.
    #[serde(default)]
    pub(super) retired: bool,
    /// A USB device arrived while locked (could spoof the reader to fprintd); fingerprint disabled
    /// until relock.
    #[serde(default)]
    pub(super) distrusted: bool,
    /// How long the broker asked this device to wait before another attempt.
    #[serde(default)]
    pub(super) cooldown_micros: u64,
    /// Failures the fingerprint module reported at this lock: an unmatched
    /// finger, or a scan it could not use. The third retires the reader. Kept,
    /// like `retired`, when a curtain is raised again over a standing lock.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(super) failed_scans: u8,
}

fn is_zero(count: &u8) -> bool {
    *count == 0
}

/// Forecast card viewport on the lock screen; intentionally reset to the present on every lock so
/// an old locked screen does not show stale pages days later.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LockForecastView {
    /// Whether the strip is walking through days rather than through hours.
    #[serde(default)]
    pub(super) days: bool,
    /// The first hour or day the strip shows, counted from the present one.
    #[serde(default)]
    pub(super) first: u8,
    /// The hour or day being read in place of the present moment, if one was
    /// chosen. Counted the same way `first` is, so it survives paging.
    #[serde(default)]
    pub(super) selected: Option<u8>,
    #[serde(default)]
    pub(super) reading: LockForecastReading,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum LockForecastReading {
    #[default]
    Degrees,
    /// How likely anything falling is, as a percentage.
    Chance,
    /// How much falls, in millimetres.
    Rainfall,
}

impl LockForecastReading {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Degrees => ui_static("Degrees"),
            Self::Chance => ui_static("Chance"),
            Self::Rainfall => ui_static("Rainfall"),
        }
    }

    /// The three of them, in the order their controls stand in.
    pub(super) const ALL: [Self; 3] = [Self::Degrees, Self::Chance, Self::Rainfall];
}

/// Deadline stored as idle age since last activity so it survives hot reload without process-local
/// Instant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IdleLock {
    pub(super) initialized: bool,
    pub(super) activity_serial: u64,
    pub(super) deadline_idle_micros: u64,
    /// Whether the previous settled answer was held by at least one standard
    /// application inhibitor or by this desktop's active recording.
    pub(super) inhibited: bool,
}

/// Translation of [`AuthenticationOutcome`] into lock-screen UI terms; decoupled from the broker's
/// raw check result because the desktop owns what is presented to the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum LockAnswer {
    HelperFailed,
    /// The stack authenticated the person and its account rules still said no.
    AccountRefused,
    /// The account's own authentication token has to be replaced first, which
    /// a locked screen deliberately cannot do.
    TokenExpired,
    AttemptsExceeded,
    /// The conversation was abandoned — by Escape, or by the generation that
    /// was holding it being replaced.
    Cancelled,
    TimedOut,
    Refused,
    /// Nothing was checked: the previous attempt's wait had not run out.
    TooSoon,
    /// Nothing was checked: what was typed was longer than a passphrase may be.
    TooLong,
    /// Nothing could be checked: this machine cannot read its own credentials.
    Unavailable,
}

/// Snapshot of the reading produced by the last volume key press; stored in state rather than
/// queried from the sound server during draw so scene composition stays a pure function of state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct VolumeNotice {
    /// Index into `DesktopState::outputs` of the screen it stands on, which is
    /// the screen the pointer was on when the key was pressed.
    pub(super) output: usize,
    /// How loud the machine is, as a percentage of the sound server's own
    /// normal volume.
    pub(super) percent: u32,
    pub(super) muted: bool,
    /// How much longer the panel stands. Counted down by the wake-ups the
    /// state asks for, and set back to the full time by every key that moves
    /// the volume again.
    pub(super) remaining_micros: u64,
}

/// Authoritative state for the bar's keyboard indicator; intentionally just two display strings
/// with no backend details so the contract stays uniform across Compose, pickers, and full IMEs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InputMethodState {
    /// The short label the bar draws, at most [`MAX_TYPING_LABEL_CHARS`]
    /// characters. Longer is refused rather than cut, because a label that
    /// widened its button would move every control left of it.
    pub(super) label: String,
    /// The longer name the tooltip and the overflow menu read.
    pub(super) detail: String,
}

pub(super) const MAX_INPUT_METHOD_DETAIL_BYTES: usize = 160;

/// The open overflow menu of the bar's status group.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StatusMenu {
    /// Index into `DesktopState::outputs` of the output whose bar opened it.
    pub(super) output: usize,
    /// Where on that bar the press landed, which is the corner the panel hangs
    /// off.
    pub(super) at: Point,
    /// The row the arrows have stopped on, if they have walked the list.
    pub(super) selected: Option<usize>,
}

/// OSD notice for non-volume hardware keys; kept separate from VolumeNotice for historical reasons,
/// while sharing its placement, duration, and layering so both behave identically.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FeedbackNotice {
    /// Index into `DesktopState::outputs` of the screen it stands on.
    pub(super) output: usize,
    /// How much longer it stands. Every further key of the same kind sets it
    /// back to the full time rather than putting a second panel up.
    pub(super) remaining_micros: u64,
    pub(super) kind: FeedbackKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "feedback", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum FeedbackKind {
    Brightness {
        percent: u8,
    },
    /// Caps Lock really turned over, as the seat's own keymap reports it.
    CapsLock {
        on: bool,
    },
    Microphone(MicrophoneNotice),
    /// Shown only when OCR-on-paste yields no text; omitted on success because the pasted text
    /// itself appears in the target field.
    PictureText(PictureTextNotice),
    Dictation(DictationNotice),
    /// Shown when an app's portal/file prompt is queued behind another prompt and stops taking
    /// input; `application` is the asking app's ID resolved to its display name.
    QuestionWaiting {
        application: String,
    },
}

/// Outcomes when OCR-on-paste yields no text; never discloses what the picture was or what was read
/// from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "picture_text", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum PictureTextNotice {
    Empty,
    Failed,
    TimedOut,
}

/// Async state of a microphone key request to the sound server, which may refuse or switch the
/// default input while the request is in flight.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "microphone", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum MicrophoneNotice {
    Working {
        /// The request this notice is waiting on, which the sound host answers
        /// under. Process-local, so a generation that replaces this one waits
        /// on nothing and says so.
        request: u64,
        /// How much longer the server is given before this is called a
        /// failure.
        remaining_micros: u64,
        muting: bool,
    },
    Applied {
        input: Option<String>,
        muted: bool,
    },
    /// There is no sound server, or it names no input to change.
    Unavailable,
    /// The server refused, or never answered.
    Failed,
    /// The server's default input changed while the request was in flight, so
    /// what was changed is not what the key was pressed about.
    Changed,
}

/// Pure elapsed-time state for the Menu button's floating mark animation; carried across reloads so
/// the mark stays in place instead of snapping back to the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SproutFloat {
    /// Index into `DesktopState::outputs` of the output whose Menu button the
    /// mark belongs to. Only the button the pointer is on floats, and the
    /// pointer is on one at a time, so one float describes the whole desktop.
    pub(super) output: usize,
    /// How long the float has been running. It eases up out of nothing at
    /// zero, so a float that has just begun draws the mark exactly where a
    /// desktop with no float at all draws it.
    pub(super) micros: u64,
    /// How long ago the pointer left the button, once it has. The float eases
    /// back to rest over this from wherever it had drifted to, and ends.
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) released_micros: Option<u64>,
}

/// Durable user preferences; unknown top-level fields are retained in carried so older generations
/// don't reject or erase newer settings.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct PersistentState {
    #[serde(default)]
    pub(super) camera: seeddesk_core::camera_portal::CameraPreferences,
    #[serde(default, skip_serializing_if = "ScreenSharingPreferences::is_default")]
    pub(super) screen_sharing: ScreenSharingPreferences,
    #[serde(default)]
    pub(super) background_portal: seeddesk_core::background_portal::BackgroundPreferences,
    #[serde(default)]
    pub(super) display_color: DisplayColorPreferences,
    #[serde(default)]
    pub(super) locale: seeddesk_locale::Preferences,
    /// The size each program nobody here wrote last had, and which of them
    /// open no window at all, so the frame a launch is answered with is the
    /// size of the window that replaces it.
    #[serde(default)]
    pub(super) launch_memory: LaunchMemory,
    #[serde(default)]
    pub(super) application_shortcuts: Vec<crate::global_shortcuts::Assignment>,
    #[serde(default)]
    pub(super) desktop_shortcuts: DesktopShortcutPreferences,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) custom_commands: Vec<CustomCommand>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) window_rules: Vec<WindowRule>,
    /// Saved window placements re-launched at each session start.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) startup_arrangements: Vec<StartupArrangement>,
    #[serde(default)]
    pub(super) autostart: BTreeMap<String, StartupMode>,
    /// What the person decided about each startup entry's use of the desktop
    /// tools, by entry ID: marked a desktop tool in Startup Applications, or
    /// answered when it asked. An entry named nowhere here asks.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) autostart_tools: BTreeMap<String, StartupToolChoice>,
    #[serde(default)]
    pub(super) power: PowerPreferences,
    #[serde(default)]
    pub(super) automatic_display: AutomaticDisplayPreferences,
    /// Timeout in whole seconds (0 = Never); missing field defaults to 10 minutes.
    #[serde(default)]
    pub(super) lock_after_seconds: LockAfterSeconds,
    /// What Super+Escape does. A profile written before the choice existed
    /// leaves it out, which reads as asking first.
    #[serde(default)]
    pub(super) shutdown_shortcut: ShutdownShortcut,
    #[serde(
        default,
        skip_serializing_if = "TouchpadGesturePreferences::is_default"
    )]
    pub(super) touchpad_gestures: TouchpadGesturePreferences,
    #[serde(default)]
    pub(super) clipboard_history: ClipboardHistoryPreferences,
    /// By stable display name (persists while unplugged); primary display's bar is never hidden
    /// even if listed.
    pub(super) hidden_bars: BTreeSet<String>,
    /// The edge each display's bar stands on, by the broker's stable display
    /// name. A display left out has its bar along the foot of the screen, and
    /// a name stays here while its monitor is away.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) bar_edges: BTreeMap<String, BarEdge>,
    /// Independent connector positions to restore when leaving Mirror primary.
    #[serde(default)]
    pub(super) extend_positions: BTreeMap<String, (i32, i32)>,
    /// Programs pinned to the window strip left-to-right (kept even when not running). New
    /// persisted fields must use #[serde(default)] so hot-reloading from an older generation does
    /// not reject the state, matching `carried` for older readers.
    #[serde(default)]
    pub(super) pinned: Vec<PinnedProgram>,
    /// When true, window strip chips stay full width with their names instead of resting as icons
    /// that expand on hover; must use #[serde(default)] for older-generation reload compatibility.
    #[serde(default)]
    pub(super) full_window_buttons: bool,
    /// Fixed length 4 for compatibility with older generations; desktops 5+ live in
    /// more_desktop_arrangements.
    #[serde(default)]
    pub(super) desktop_arrangements: [DesktopArrangement; ORIGINAL_DESKTOP_COUNT],
    /// How the fifth desktop and each one after it arranges its windows, in
    /// order. Left out while every one of them stands free.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) more_desktop_arrangements: Vec<DesktopArrangement>,
    /// How many desktops the person keeps. Left out while it is the ordinary
    /// four.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) desktop_count: Option<u8>,
    /// Whether every display switches its own desktop or all of them switch
    /// together. Left out while each switches its own.
    #[serde(default, skip_serializing_if = "DesktopSwitching::is_default")]
    pub(super) desktop_switching: DesktopSwitching,
    /// Share of screen work area in ten-thousandths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) dropdown_terminal_height: Option<u32>,
    /// The camera inset's size and corner as the person last left them. A
    /// desktop written before the inset existed leaves them out, which is
    /// the medium size in the bottom-right corner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) camera_inset_size: Option<CameraInsetSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) camera_inset_corner: Option<CameraInsetCorner>,
    /// Whether application notifications collect silently. This is a choice,
    /// not a transient panel state, so the broker keeps it across sessions.
    #[serde(default)]
    pub(super) do_not_disturb: bool,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "deserialize_notification_preferences"
    )]
    pub(super) notification_preferences: BTreeMap<String, NotificationMode>,
    #[serde(default)]
    pub(super) screen_reader: bool,
    #[serde(default)]
    pub(super) zoom: ZoomChoice,
    #[serde(default)]
    pub(super) bounce_keys: BounceKeys,
    #[serde(default)]
    pub(super) slow_keys: SlowKeys,
    #[serde(default)]
    pub(super) sticky_keys: bool,
    #[serde(default)]
    pub(super) mouse_keys: bool,
    /// Explicit opt-in settings only; hover, elapsed dwell and holds never migrate.
    #[serde(default)]
    pub(super) dwell: seeddesk_ui::accessibility::dwell::DwellSettings,
    /// Warnings dismissed while active; cleared when a completed source snapshot omits them so
    /// later occurrences reappear.
    #[serde(default)]
    pub(super) deleted_warnings: BTreeSet<WarningIdentity>,
    /// Audio consent is intentionally omitted here so every recording tool starts with mic/system
    /// audio off.
    #[serde(default)]
    pub(super) recording_quality: RecordingQuality,
    /// User-selected keyboard layout persisted across sessions; None uses the desktop's declared
    /// default layout.
    #[serde(default)]
    pub(super) keyboard: Option<KeyboardChoice>,
    /// How the person chose to have held keys repeat, or nothing while held
    /// keys repeat on this desktop's own schedule.
    #[serde(default)]
    pub(super) key_repeat: Option<KeyRepeatPolicy>,
    /// Global remains the default. Only this opt-in mode survives logout.
    #[serde(default)]
    pub(super) keyboard_layout_mode: KeyboardLayoutMode,
    /// The input method the person chose, and whether they are typing
    /// through it, or nothing for a person who types on their layout alone.
    #[serde(default)]
    pub(super) input_method: Option<InputMethodChoice>,
    #[serde(default)]
    pub(super) dictation: DictationChoice,
    /// Explicit per-device choices; an old or empty profile inherits the
    /// existing flat, neutral-speed pointer policy and device defaults.
    #[serde(default)]
    pub(super) mouse_devices: BTreeMap<String, PointerSettings>,
    /// Only confirmed configured tablet overrides, keyed by stable identity.
    #[serde(default)]
    pub(super) tablet_devices: BTreeMap<String, seeddesk_core::desktop_protocol::TabletSettings>,
    /// A known collision must not become a match merely because one twin left.
    /// Oldest first: a full history forgets its oldest disconnected entry.
    #[serde(default)]
    pub(super) mouse_identity_conflicts: Vec<String>,
    /// Set only by an earlier desktop whose history filled; it refuses every
    /// device until the person forgets the history in Settings.
    #[serde(default)]
    pub(super) mouse_identity_history_exhausted: bool,
    /// Whether the desktop has already offered fingerprint unlocking, or
    /// found the account had fingers enrolled, or found that this computer
    /// has no reader. It offers once, ever.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) fingerprint_invitation_done: bool,
    /// The repository whose app saved global shortcuts were approved for, by
    /// app id. A choice naming another repository does not count for a later
    /// app that takes the id; an unnamed choice counts for whichever app holds
    /// the id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) shortcut_repositories: BTreeMap<String, String>,
    /// The repository whose app stored saved-window data, by app id. Data kept
    /// with a saved window is handed back only to an app of that repository;
    /// an unnamed entry counts for whichever app holds the id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) startup_data_repositories: BTreeMap<String, String>,
    /// Kept **Always allow** answers for sandboxed repository apps and
    /// Flatpaks touching SeedDesk's own places. Left out by older states.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) own_files_allowed: Vec<KeptOwnFiles>,
    /// Durable settings written by another generation, retained until a
    /// generation which understands them runs again.
    #[serde(flatten)]
    pub(super) carried: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct LockAfterSeconds(pub(super) u64);

impl Default for LockAfterSeconds {
    fn default() -> Self {
        Self(DEFAULT_LOCK_AFTER_SECONDS)
    }
}

/// Desktop context menu state; panel items are derived rather than stored so a renamed or removed
/// entry takes its menu with it instead of acting on a replacement.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DesktopMenu {
    /// Index into `DesktopState::outputs` of the output showing the menu.
    pub(super) output: usize,
    /// Where on the desktop the press that opened it landed, which is the
    /// corner the panel hangs off.
    pub(super) at: Point,
    /// The entry the menu is about, under the name the directory holds it by,
    /// or `None` for a menu about the desktop itself. A name rather than a
    /// tile, for the same reason a press on the grid arms a name.
    pub(super) entry: Option<Vec<u8>>,
    /// The row the arrows have stopped on, if they have walked the list.
    pub(super) selected: Option<usize>,
}

/// Bar context menu state; rows are derived from current settings rather than stored so changes
/// made while open appear live.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BarMenu {
    /// Index into `DesktopState::outputs` of the output whose bar opened it.
    pub(super) output: usize,
    /// Where on that bar the press landed, which is the corner the panel hangs
    /// off.
    pub(super) at: Point,
    /// The row the arrows have stopped on, if they have walked the list.
    pub(super) selected: Option<usize>,
}

/// Open menu for a bar button; panel position and rows are recomputed on demand rather than stored
/// so they stay consistent if the window is maximized, hidden, or closed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WindowMenu {
    /// Index into `DesktopState::outputs` of the output showing the menu.
    pub(super) output: usize,
    /// Menu target (window or pinned program); serialized as "window" so menus open across a
    /// generation reload remain readable.
    #[serde(rename = "window")]
    pub(super) target: BarTarget,
    /// Press anchor when opened from a chip's window-list row (whose popup closes immediately), or
    /// None when opened on the persistent chip button itself (also the pre-row legacy case).
    pub(super) at: Option<Point>,
    /// True when the menu acts on all windows grouped under the chip while target still identifies
    /// the chip slot itself; defaults to false for pre-chip state.
    #[serde(default)]
    pub(super) whole_chip: bool,
    /// Pixel position; older generations open at the original alignment.
    #[serde(default)]
    pub(super) scroll: Option<i32>,
}

/// An active drag that reorders a bar button among the strip's own places. The
/// button stays in a place the whole time; motion only chooses which place it
/// occupies next.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BarButtonDrag {
    /// Moving strip slot (pinned program group or standalone window); serialized as "window" for
    /// generation-reload compatibility like WindowMenu::target.
    #[serde(rename = "window")]
    pub(super) slot: BarTarget,
    pub(super) button: u32,
    /// Index into `DesktopState::outputs` of the bar whose strip the press
    /// started on. The places are taken from that strip; the shared order it
    /// updates is what every other bar then draws.
    pub(super) output: usize,
}

/// The single open bar chip popup, keyed by both output and target because all bars share the same
/// list while only the hovered bar opens.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OpenChip {
    /// Index into `DesktopState::outputs` of the output whose bar carries it.
    pub(super) output: usize,
    /// What the open chip stands for: the window it switches to, or the program
    /// it would start. Written out under the name a chip standing for a window
    /// alone was written under, for the reason [`WindowMenu::target`] is.
    #[serde(rename = "window")]
    pub(super) target: BarTarget,
}

/// Temporary preview isolating one hovered chip-row window without changing stacking order or
/// focus, storing prior state to restore on exit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WindowPeek {
    pub(super) window: u64,
    /// Windows already hidden before the peek began, so ending the peek re-hides them (including
    /// the peeked window if it was previously hidden).
    pub(super) away: Vec<u64>,
    /// Window to re-focus when peek ends; no window holds keyboard focus during the peek itself.
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) restore_focus: Option<u64>,
}

/// Active window switcher state (displayed Tab order); defers automatic live-order updates, keeps
/// departed windows as unavailable slots until pointer/press ends, and closes on reload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Switcher {
    /// The actual outgoing keyboard window, latched by a Ctrl-modified Tab.
    #[serde(default)]
    pub(super) retain_window: Option<u64>,
    /// Index into `DesktopState::outputs` of the output showing the panel.
    pub(super) output: usize,
    /// The windows the switcher steps through, front to back, with the window
    /// that held the keyboard when it opened first: that is the one a gesture
    /// that ends without stepping anywhere goes back to.
    pub(super) order: Vec<u64>,
    /// Which of `order` takes the keyboard if Alt is let go now.
    pub(super) index: usize,
    /// Topmost visible row index in order; stored rather than derived from index so pointer hover
    /// doesn't scroll the list.
    #[serde(default)]
    pub(super) first: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Calendar {
    pub(super) identity: SurfaceIdentity,
    /// Index into `DesktopState::outputs` of the output showing the panel.
    pub(super) output: usize,
    /// The month on view, held as the civil month it is rather than as an
    /// offset from today, so a tick over midnight never moves the view.
    pub(super) year: i32,
    /// 1 through 12.
    pub(super) month: u8,
}

/// Open warning window state; warning items are excluded so a generation reload re-queries
/// collectors instead of preserving stale concerns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WarningWindow {
    pub(super) output: usize,
    pub(super) first: usize,
}

/// A command the warning window opens SeedTerm with, ready to edit and never
/// submitted: only the person's Enter key runs it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum TerminalCommand {
    /// Every native package upgrade the desktop lists, offered by a press on
    /// the row counting them.
    PackageUpdate,
    /// Every package upgrade waiting on one Gate Runner Server, offered by a
    /// press on that server's row: its SSH host alias, and the package tool
    /// it upgrades with, by that tool's update source.
    ServerPackageUpdate { alias: String, source: String },
    /// `make update` in the checkout an official update reaches by a plain
    /// fast-forward, offered by a press on that row.
    OfficialUpgrade { checkout: std::path::PathBuf },
}

impl TerminalCommand {
    pub(super) fn of(warning: &crate::warnings::Warning) -> Option<Self> {
        if warning.is_package_upgrade() {
            return Some(Self::PackageUpdate);
        }
        if let Some(checkout) = warning.official_fast_forward() {
            return Some(Self::OfficialUpgrade {
                checkout: checkout.to_owned(),
            });
        }
        warning
            .server_package_upgrade()
            .map(|upgrade| Self::ServerPackageUpdate {
                alias: upgrade.alias.clone(),
                source: upgrade.backend.update_source().to_owned(),
            })
    }

    /// The words the terminal starts with: none for a server command naming
    /// an alias or package tool no server can have, or for a checkout path
    /// the command cannot carry as plain text.
    pub(super) fn text(&self) -> Option<String> {
        match self {
            Self::PackageUpdate => Some(crate::warnings::package_update_command().to_owned()),
            Self::ServerPackageUpdate { alias, source } => {
                seeddesk_core::native_packages::Backend::all()
                    .iter()
                    .find(|backend| backend.update_source() == source)
                    .and_then(|backend| crate::warnings::server_update_command(alias, *backend))
            }
            Self::OfficialUpgrade { checkout } => {
                crate::warnings::official_update_command(checkout)
            }
        }
    }
}

/// Returns None instead of failing deserialization if another generation offered an unknown command
/// variant.
fn offered_terminal_command<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<TerminalCommand>, D::Error> {
    Ok(Option::<serde_json::Value>::deserialize(deserializer)?
        .and_then(|command| TerminalCommand::deserialize(command).ok()))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Snip {
    /// Broker-held still frame from Print press; picture mode crops it, video mode keeps it
    /// retained while showing live clients.
    pub(super) frame: u64,
    /// Index into `DesktopState::outputs` of the output carrying the toolbar.
    /// The veil covers every screen, but the toolbar stands on one — the
    /// screen the pointer was on when the tool was opened.
    pub(super) output: usize,
    pub(super) mode: SnipMode,
    /// Whether to capture a picture or recording; orthogonal to mode, so any target mode can be
    /// either.
    pub(super) kind: SnipKind,
    pub(super) quality: RecordingQuality,
    pub(super) microphone: bool,
    pub(super) system: bool,
    /// Whether the recording shows the camera inset in a corner. Like the
    /// audio choices it starts off with every opening of the tool. A
    /// generation older than the choice leaves it out, which is off.
    #[serde(default)]
    pub(super) camera: bool,
    /// The display layout and window targets as they stood in the held frame,
    /// so choosing a picture never follows something that moved after Print.
    pub(super) outputs: Vec<Rect>,
    pub(super) windows: Vec<SnipWindow>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) focused_window: Option<u64>,
    /// Active selection drag storing only the start point; the opposite corner comes from the live
    /// pointer so the box cannot lag or disagree.
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) drag: Option<SnipDrag>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SnipWindow {
    pub(super) window: u64,
    /// The complete window rectangle used to decide which frozen window the
    /// pointer is over, including server-side chrome.
    pub(super) hit_rectangle: Rect,
    /// The client-content rectangle the existing Window picture mode copies.
    /// Keeping it separate preserves title-bar hit testing without adding the
    /// shell's frame to the resulting picture.
    pub(super) capture_rectangle: Rect,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum SnipMode {
    #[default]
    Region,
    /// One canonical client surface, isolated from overlapping windows and
    /// SeedDesk chrome by the broker's generic window capture source.
    Window,
    /// The whole screen the pointer is over.
    Screen,
    /// Every screen at once, as one picture.
    Everything,
}

impl SnipMode {
    /// The modes in the order the toolbar offers them, which is also the order
    /// the digit keys select them in.
    pub(super) const ALL: [Self; 4] = [Self::Region, Self::Window, Self::Screen, Self::Everything];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Region => ui_static("1 Region"),
            Self::Window => ui_static("2 Window"),
            Self::Screen => ui_static("3 Screen"),
            Self::Everything => ui_static("4 All displays"),
        }
    }

    /// User hint string; must always explain how to cancel (since snip grabs the desktop) and, for
    /// recordings, how to stop (since the toolbar disappears once recording starts).
    pub(super) fn hint(self, kind: SnipKind) -> &'static str {
        match (self, kind) {
            (Self::Region, SnipKind::Picture) => ui_static("Drag out a rectangle. Esc cancels."),
            (Self::Window, SnipKind::Picture) => {
                ui_static("Click a window, or press Enter for the focused window. Esc cancels.")
            }
            (Self::Screen, SnipKind::Picture) => {
                ui_static("Click a screen, or press Enter for this one. Esc cancels.")
            }
            (Self::Everything, SnipKind::Picture) => {
                ui_static("Click anywhere, or press Enter. Esc cancels.")
            }
            (Self::Region, SnipKind::Video) => {
                ui_static("Drag out a rectangle to record it. Print stops the recording; Esc cancels.")
            }
            (Self::Window, SnipKind::Video) => {
                ui_static("Click a window, or Enter records the focused window. Print stops; Esc cancels.")
            }
            (Self::Screen, SnipKind::Video) => {
                ui_static("Click a screen to record, or press Enter for this one. Print stops the recording; Esc cancels.")
            }
            (Self::Everything, SnipKind::Video) => {
                ui_static("Click anywhere to record every screen, or press Enter. Print stops the recording; Esc cancels.")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum SnipKind {
    /// A picture, copied to the clipboard, which is what the Print key has
    /// always done.
    #[default]
    Picture,
    /// A recording, written to a file until it is stopped.
    Video,
}

impl SnipKind {
    /// Both, in the order the toolbar offers them and the digit keys select
    /// them, continuing the numbering the modes start.
    pub(super) const ALL: [Self; 2] = [Self::Picture, Self::Video];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Picture => ui_static("5 Picture"),
            Self::Video => ui_static("6 Video"),
        }
    }
}

/// Three intentionally different recording tradeoffs, in user-facing terms.
/// Every member changes scale, rate, encoder work, and compression quality.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum RecordingQuality {
    Smaller,
    #[default]
    Balanced,
    High,
}

impl RecordingQuality {
    pub(super) const ALL: [Self; 3] = [Self::Smaller, Self::Balanced, Self::High];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Smaller => ui_static("7 Smaller file"),
            Self::Balanced => ui_static("8 Balanced"),
            Self::High => ui_static("9 High quality"),
        }
    }

    pub(super) const fn key(self) -> &'static str {
        match self {
            Self::Smaller => "smaller",
            Self::Balanced => "balanced",
            Self::High => "high",
        }
    }

    pub(super) fn from_key(key: &str) -> Option<Self> {
        match key {
            "smaller" => Some(Self::Smaller),
            "balanced" => Some(Self::Balanced),
            "high" => Some(Self::High),
            _ => None,
        }
    }

    pub(super) const fn scale_percent(self) -> u32 {
        match self {
            Self::Smaller => 50,
            Self::Balanced => 75,
            Self::High => 100,
        }
    }

    pub(super) const fn frames_per_second(self) -> u32 {
        match self {
            Self::Smaller => 24,
            Self::Balanced => 30,
            Self::High => 60,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct MediaWarning {
    #[serde(default)]
    pub(super) id: u64,
    pub(super) output: usize,
    pub(super) capture: Option<u64>,
    pub(super) lines: Vec<String>,
}

/// The recording this desktop started and has not been told the end of.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Recording {
    #[serde(default)]
    pub(super) audio_lost: Vec<DesktopCaptureAudioLoss>,

    /// The broker-side capture stream, named by this desktop when it asked for
    /// one and used for every later mention of it.
    pub(super) capture: u64,
    pub(super) output: usize,
    /// Output file path chosen and tracked by the desktop; the broker only produces stream frames
    /// and is unaware of where they are written.
    pub(super) path: String,
    /// Initial capture outline and legacy migration fallback (None allowed so older generations can
    /// reload mid-recording without a frame); window sources re-resolve from canonical identity
    /// each frame.
    pub(super) region: Option<Rect>,
    pub(super) source: DesktopCaptureSource,
    pub(super) quality: RecordingQuality,
    pub(super) scale_percent: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) frames_per_second: u32,
    pub(super) microphone: Option<Vec<u8>>,
    pub(super) system: Option<Vec<u8>>,
    /// Stop or Lock has closed the broker-facing input and every sensitive
    /// source, while the helper is still finishing the private media draft.
    /// Older running-recording state omitted this field and remains live.
    #[serde(default)]
    pub(super) finalizing: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) stop_reason: Option<RecordingFailure>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RecordingNotice {
    #[serde(default)]
    pub(super) audio_lost: Vec<DesktopCaptureAudioLoss>,

    /// The file that was written, or `None` when the recording failed and
    /// there is no file worth naming.
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) path: Option<String>,
    /// Auto-stop cause when not stopped manually (the file is saved either way); None for manual
    /// stops or legacy notices.
    #[serde(default)]
    pub(super) reason: Option<RecordingFailure>,
    /// Wall-clock seconds left before the bar stops showing this. Counted down
    /// on the clock's own tick, which is the one measure of time this
    /// generation is given.
    pub(super) seconds: u32,
}

/// One Print picture being saved: the held frame and region the clipboard
/// copy was made from, the capture that writes them, and how far it got.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PictureSave {
    pub(super) frame: u64,
    pub(super) region: Rect,
    pub(super) capture: u64,
    /// The display a failure is reported on: the one the tool stood on.
    pub(super) output: usize,
    pub(super) phase: PictureSavePhase,
    /// Where the saver says it put the picture, once it has named it. A saver
    /// that never says leaves the picture saved without a notice about it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) saved: Option<SavedPicture>,
}

/// A saved picture's notice popup, counted down on the desktop's clock.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScreenshotPopup {
    pub(super) key: notifications::NotificationKey,
    pub(super) seconds: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SavedPicture {
    /// The absolute path of the named file.
    pub(super) path: Vec<u8>,
    pub(super) thumbnail: Option<notifications::NotificationIcon>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum PictureSavePhase {
    /// The saver is starting. The frame stays held, unshown, for it.
    Starting,
    /// The broker is writing the held region into the saver's private file.
    Writing { request: u64 },
    /// The picture is written and the frame released; the saver is giving
    /// the file its name, and its exit says whether it did.
    Naming,
}

impl PictureSave {
    pub(super) fn held_frame(&self) -> Option<HeldDesktopFrame> {
        (self.phase != PictureSavePhase::Naming).then_some(HeldDesktopFrame {
            frame: self.frame,
            presented: false,
        })
    }
}

/// Tracks the bounded helper moving a finished draft to ~/Videos so the returning job can be
/// matched; the bar must not report a saved file until it succeeds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RecordingSave {
    #[serde(default)]
    pub(super) audio_lost: Vec<DesktopCaptureAudioLoss>,

    #[serde(default)]
    pub(super) destination: Option<seeddesk_core::recording_store::VideoDestination>,
    pub(super) job: u64,
    /// The private draft being claimed. The saver removes it once the visible
    /// copy exists, so a failed save leaves it where a later one can find it.
    pub(super) draft: String,
    pub(super) saved: String,
    /// Carried through the save so the bar can say why a recording the desktop
    /// stopped by itself ended when it did.
    #[serde(default)]
    pub(super) reason: Option<RecordingFailure>,
}

/// Why a recording ended when it did, on the occasions the desktop rather than
/// the person decided it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum RecordingFailure {
    Capture,
    AudioChanged,
    TargetChanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SnipDrag {
    pub(super) button: u32,
    pub(super) origin: Point,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WidgetPicker {
    pub(super) picker: u64,
    /// Which broker-owned result this otherwise shared modal interaction is
    /// collecting. Widget picks may query client providers and walk their
    /// hierarchy; process picks select one canonical window as a whole.
    #[serde(default)]
    pub(super) purpose: DesktopPickerPurpose,
    /// The newest query serial issued for this pick.  A late answer to an
    /// earlier point is discarded instead of moving the highlight backwards.
    pub(super) query: u32,
    /// Canonical window owning the current context, or `None` for shell art.
    /// Kept after an answer arrives so pointer motion can distinguish two
    /// windows belonging to the same application without querying either.
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) window: Option<u64>,
    pub(super) inspection: WidgetInspection,
    pub(super) selected: usize,
    /// A primary press froze this answer and the matching release is still
    /// owed. Keeping the claim through that release swallows the whole click,
    /// never leaking an unmatched release to the application underneath.
    pub(super) confirming: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum DesktopPickerPurpose {
    #[default]
    Widget,
    WindowProcess,
    /// Take Over offers the window picked to a chat to control.
    WindowControl,
}

impl DesktopPickerPurpose {
    pub(super) fn picks_whole_window(self) -> bool {
        matches!(self, Self::WindowProcess | Self::WindowControl)
    }
}

/// Staged display settings draft; nothing reaches hardware until Apply sends a complete
/// configuration accepted by the broker.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DisplaySettings {
    pub(super) identity: SurfaceIdentity,
    /// Index into `DesktopState::outputs` of the output showing the panel.
    pub(super) output: usize,
    /// Index into this draft's connector identities, including disabled ones.
    pub(super) selected: usize,
    pub(super) connectors: Vec<String>,
    /// The pending edit of every display, index-aligned with the inventory.
    pub(super) displays: Vec<PendingDisplay>,
    #[serde(default)]
    pub(super) extend_positions: Vec<(i32, i32)>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) drag: Option<TileDrag>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) scale_drag: Option<ScaleDrag>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingDisplay {
    pub(super) enabled: bool,
    /// Top-left corner in desktop logical coordinates.
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) mode: DisplayMode,
    #[serde(default)]
    pub(super) orientation: DisplayOrientation,
    #[serde(default)]
    pub(super) mirrored: bool,
    pub(super) scale_percent: u32,
    pub(super) primary: bool,
    /// Whether this display would carry the bar. The pending primary always
    /// does, so the applied choice never hides every bar at once.
    pub(super) bar: bool,
    #[serde(default, skip_serializing_if = "BarEdge::is_default")]
    pub(super) bar_edge: BarEdge,
    #[serde(default)]
    pub(super) adaptive_sync: DisplayAdaptiveSync,
}

impl PendingDisplay {
    /// The logical size this display would occupy. A pending edit only ever
    /// holds combinations the protocol accepts, so the fallback never runs in
    /// practice; it keeps a hostile stored state from producing no rectangle.
    pub(super) fn size(self) -> (i32, i32) {
        oriented_display_size(self.mode, self.scale_percent, self.orientation)
            .unwrap_or((self.mode.width.max(1), self.mode.height.max(1)))
    }

    pub(super) fn rectangle(self) -> Rect {
        let (width, height) = self.size();
        Rect {
            x: self.x,
            y: self.y,
            width,
            height,
        }
    }
}

/// An active drag of one display across the settings preview: the pointer
/// button holding it and the pointer's constant offset from its origin, both
/// in desktop coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TileDrag {
    pub(super) display: usize,
    pub(super) button: u32,
    pub(super) offset_x: f64,
    pub(super) offset_y: f64,
}

/// Active render-scale drag; computes scale from the initial press state rather than accumulating
/// rounding so dragging out and back restores the starting scale.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScaleDrag {
    pub(super) display: usize,
    pub(super) button: u32,
    pub(super) start_scale_percent: u32,
    pub(super) start_pointer_x: f64,
}

/// An active interactive window move: the pointer button holding the window
/// and the pointer's constant offset from the window origin.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WindowDrag {
    #[serde(default)]
    pub(super) drag_id: Option<seeddesk_core::desktop_protocol::DesktopDragId>,
    pub(super) window: u64,
    pub(super) button: u32,
    pub(super) offset_x: f64,
    pub(super) offset_y: f64,
}

/// Title-bar press awaiting drag threshold (needed only for arranged windows, which restore their
/// free rect on drag start); start_pointer preserves full motion without threshold lag.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingWindowDrag {
    pub(super) window: u64,
    pub(super) button: u32,
    pub(super) start_pointer: Point,
}

/// Snap target under an active window drag; pairing slot with its derived work-area area guarantees
/// preview and drop placement cannot disagree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WindowSnapTarget {
    pub(super) area: Rect,
    pub(super) slot: WindowSlot,
    pub(super) rectangle: Rect,
}

/// An active interactive window resize. The grabbed edges follow the pointer
/// by the exact distance it traveled since the press, so every motion derives
/// the rectangle from this fixed start instead of accumulating rounding.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WindowResize {
    pub(super) window: u64,
    pub(super) button: u32,
    pub(super) edges: ResizeEdges,
    pub(super) start_rectangle: Rect,
    pub(super) start_pointer: Point,
}

/// The grabbed sides of a resize: one for an edge, both for a corner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ResizeEdges {
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) horizontal: Option<HorizontalResizeEdge>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) vertical: Option<VerticalResizeEdge>,
}

impl std::hash::Hash for ResizeEdges {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (
            self.horizontal.map(|edge| edge as u8),
            self.vertical.map(|edge| edge as u8),
        )
            .hash(state);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum HorizontalResizeEdge {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum VerticalResizeEdge {
    Top,
    Bottom,
}

#[cfg(test)]
pub(super) fn decode_generation_state(value: &serde_json::Value) -> Result<GenerationState> {
    decode_private(value)
}

pub(super) fn generation_state(state: &DesktopState) -> Rc<GenerationState> {
    state.generation_state.shared()
}

/// The same state as a copy of its own. A writer needs one, and so does
/// anything that wants to keep a piece of the state past the read; every
/// other reader shares the value above instead.
pub(super) fn owned_generation_state(state: &DesktopState) -> GenerationState {
    GenerationState::clone(&generation_state(state))
}

pub(super) fn write_persistent_state(state: &mut DesktopState, persistent: PersistentState) {
    state.persistent_state.write(persistent);
}

/// Replaces generation state and prunes external file-chooser selection staging no longer
/// referenced by generation.
pub(super) fn write_generation_state(state: &mut DesktopState, generation: GenerationState) {
    super::file_chooser::retain_selection_staging(&generation);
    state.generation_state.write(generation);
}

/// Skips writing if state is unchanged, except an unwritten state is always materialized for
/// restore-path distinction.
pub(super) fn update_generation_state(
    state: &mut DesktopState,
    update: impl FnOnce(&mut GenerationState),
) {
    let held = generation_state(state);
    let mut generation = GenerationState::clone(&held);
    update(&mut generation);
    if generation.has_portal_work() && generation.portal_policy_version == 0 {
        generation.portal_policy_version = portal::POLICY_WIRE_VERSION;
    }
    write_generation_state_if_changed(state, generation);
}

/// Commit an already-owned update unless it changed nothing. Like
/// closure-based updates, a first write still materializes an empty state.
pub(super) fn write_generation_state_if_changed(
    state: &mut DesktopState,
    mut generation: GenerationState,
) {
    let held = generation_state(state);
    if !Rc::ptr_eq(&generation.notifications.0, &held.notifications.0) {
        prune_notification_provenance(&mut generation);
        portal_notifications::reconcile_archive(&mut generation);
    }
    if !state.generation_state.is_null() && generation == *held {
        return;
    }
    write_generation_state(state, generation);
}

/// Updates only `clock` (when already populated and not rolling the calendar
/// month) or `frame_rates`, preserving `semantic_version` so idle reader
/// descriptions can refresh clock labels without re-probing shell geometry.
pub(super) fn update_generation_clock_or_frame_rates(
    state: &mut DesktopState,
    update: impl FnOnce(&mut GenerationState),
) {
    let held = generation_state(state);
    let mut generation = GenerationState::clone(&held);
    update(&mut generation);
    if !state.generation_state.is_null() && generation == *held {
        return;
    }
    state
        .generation_state
        .write_keeping_semantic_version(generation);
}

fn serialize_recording_saves<S: serde::Serializer>(
    saves: &[RecordingSave],
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    match saves {
        [] => serializer.serialize_none(),
        [save] => serializer.serialize_some(save),
        _ => saves.serialize(serializer),
    }
}

fn deserialize_recording_saves<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<RecordingSave>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Saves {
        One(RecordingSave),
        Many(Vec<RecordingSave>),
    }
    Ok(match Option::<Saves>::deserialize(deserializer)? {
        None => Vec::new(),
        Some(Saves::One(save)) => vec![save],
        Some(Saves::Many(saves)) => saves,
    })
}
