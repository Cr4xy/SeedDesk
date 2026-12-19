use super::*;
use crate::themed;

/// 4096^2 pixels fit MAX_MUTATOR_FRAME_BYTES; bounds CPU frame + 3 compositor buffers to 256 MiB
/// against hostile configure/scale.
pub(crate) const MAX_MUTATOR_DEVICE_EXTENT: u32 = 8_192;
pub(crate) const MAX_MUTATOR_FRAME_BYTES: usize = 64 * 1024 * 1024;
/// Three slots let a new frame paint while one displays and another is queued, while still applying
/// compositor backpressure if release is withheld.
pub(crate) const MAX_MUTATOR_FRAME_BUFFERS: usize = 3;
/// Shared-memory ceiling across active and compositor-pinned SlotPool generations; count bounds
/// alone do not bound bytes.
pub(crate) const MAX_MUTATOR_POOL_RETAINED_BYTES: usize = MAX_MUTATOR_FRAME_BYTES * 8;
pub(crate) const MAX_MUTATOR_FONT_BYTES: u64 = 32 * 1024 * 1024;
pub(crate) const MAX_INACTIVE_TRANSCRIPT_BYTES: usize = 16 * 1024;
/// Recomputable transcript payloads across unopened conversations. Catalog
/// metadata has no count ceiling; evicted text is read from its durable log
/// when the person opens the conversation.
pub(crate) const MAX_INACTIVE_TRANSCRIPTS_BYTES: usize = 16 * 1024 * 1024;
/// Caps queued restores when switching chats rapidly: entries are deduplicated per chat, evicting
/// the oldest abandoned read first.
pub(crate) const MAX_QUEUED_TRANSCRIPT_RESTORES: usize = 64;
/// Caps catch-up polls after a durable read completes so an appending worker turn is absorbed
/// without letting a streaming chat monopolize the Wayland thread.
pub(crate) const MAX_TRANSCRIPT_RESTORE_CATCHUP_POLLS: usize = 4;
pub(crate) const MAX_KEY_REPEAT_RATE: u32 = 100;
pub(crate) const MAX_PASTES_PER_LOOP: usize = 4;
/// Bounded independently of clipboard reads because each Wayland DND pipe read holds a thread until
/// the peer closes it.
pub(crate) const MAX_PENDING_FILE_DROPS: usize = 4;
/// A URI list contains paths rather than file contents. This is ample room for
/// one maximum-length local pathname plus comments while keeping a hostile
/// drag source from retaining an arbitrary message in the result channel.
pub(crate) const MAX_FILE_DROP_URI_LIST_BYTES: u64 = 64 * 1024;
pub(crate) const FILE_DROP_MIME_TYPE: &str = "text/uri-list";
pub(crate) const MAX_SHARED_TAILS_PER_POLL: usize = 4;
/// Caps queued change notices per early-read lane so a pathological directory cannot retain an
/// entry per chat in the store.
pub(crate) const MAX_QUEUED_CHAT_CHANGE_NOTICES: usize = 1_024;
pub(crate) const MAX_QUEUED_HOST_PROBES: usize = 4_096;
/// Host snapshots prompted by change notices in one UI turn. Notices are
/// rare reader actions, but the bound keeps a pathological notice directory
/// from turning one frame into an unbounded IPC burst.
pub(crate) const MAX_NOTICED_HOST_PROBES_PER_TURN: usize = 8;
pub(crate) const MAX_WORKSPACE_CLEANUPS: usize = 4;
pub(crate) const MAX_WORKSPACE_CLEANUP_SCANS_PER_POLL: usize = 16;
/// Matches the background probe interval so retries do not race against the same stale snapshot
/// revision.
pub(crate) const ARCHIVED_HOST_RETIREMENT_RETRY_INTERVAL: Duration = Duration::from_secs(5);

/// Defer chats with an in-flight snapshot to the back of the queue so notices are not spent on
/// stale reads or blocked by one slow host.
pub(crate) fn noticed_host_probe_visits(
    noticed: &mut VecDeque<String>,
    mut lookup: impl FnMut(&str) -> Option<(usize, bool)>,
) -> Vec<usize> {
    let mut visits = Vec::new();
    let scans = noticed.len();
    for _ in 0..scans {
        if visits.len() >= MAX_NOTICED_HOST_PROBES_PER_TURN {
            break;
        }
        let Some(identity) = noticed.pop_front() else {
            break;
        };
        let Some((index, snapshot_pending)) = lookup(&identity) else {
            continue;
        };
        if snapshot_pending {
            noticed.push_back(identity);
        } else {
            visits.push(index);
        }
    }
    visits
}

/// Initial sidebar width for new windows; divider drags adjust it per-window only for that window's
/// lifetime.
pub(crate) const DEFAULT_SIDEBAR_WIDTH: i32 = 230;
/// The smallest window the Mutator asks the desktop to give it, which every
/// layout is made to fit.
pub(crate) const MINIMUM_WINDOW: (u32, u32) = (640, 480);
/// Polls local free space via `statvfs` every 5s instead of on the frame loop, as free space
/// changes over minutes.
pub(crate) const WORKSPACE_SPACE_POLL_INTERVAL: Duration = Duration::from_secs(5);
/// How far a press on a chat row must travel before it stops being a click.
/// Under it the press still selects and renames, so a shaky hand keeps
/// reaching the chat it landed on.
pub(crate) const CHAT_DRAG_THRESHOLD: f64 = 4.0;
pub(crate) const CHAT_DROP_SETTLE: Duration = Duration::from_millis(160);
/// Auto-scroll intervals when dragging chats at list edges (fast when pushed >=1 row past); the
/// first row waits an interval too so grazing the edge does not scroll.
pub(crate) const CHAT_DRAG_SCROLL_INTERVAL: Duration = Duration::from_millis(180);
pub(crate) const CHAT_DRAG_FAST_SCROLL_INTERVAL: Duration = Duration::from_millis(60);
/// Off: nothing is running and nothing is held, and a press asks for one.
pub(crate) fn header_vm_off_color() -> Color {
    themed(|palette| palette.header.vm_off)
}
/// Waiting for a slot, booting, or shutting down.
pub(crate) fn header_vm_pending_color() -> Color {
    themed(|palette| palette.header.vm_pending)
}
/// Ready: a guest is running and this chat's tools can reach it.
pub(crate) fn header_vm_ready_color() -> Color {
    themed(|palette| palette.header.vm_ready)
}
/// The last request produced no VM.
pub(crate) fn header_vm_failed_color() -> Color {
    themed(|palette| palette.header.vm_failed)
}
/// Minimum pause after one frame before requesting the next; prevents a fast guest dump/PNG/decode
/// round trip from spinning while yielding smooth updates.
pub(crate) const VM_SCREEN_REFRESH_INTERVAL: Duration = Duration::from_millis(120);
/// Frame age threshold after which the viewer flags the guest screen as stale.
pub(crate) const VM_SCREEN_STALE_AFTER: Duration = Duration::from_secs(2);
/// Ordered from MIME declarations to X11 selection atoms expected by Xwayland clients.
pub(crate) const CLIPBOARD_TEXT_MIME_TYPES: &[&str] = &[
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "TEXT",
    "STRING",
];
/// Prefix reserved for asynchronous pastes into template-name cards. Each
/// card adds a nonce so a delayed read cannot reach a later card opened in
/// its place. Neither form can be confused with a chat identity.
pub(crate) const TEMPLATE_NAME_PASTE_TARGET_PREFIX: &str = "panel:template-name:";
/// Prefix reserved for asynchronous pastes into the template chooser's
/// message field, which adds a nonce of its own for the same reason.
pub(crate) const TEMPLATE_MESSAGE_PASTE_TARGET_PREFIX: &str = "panel:template-message:";
/// The address an asynchronous paste into the harness wishlist's comment
/// field returns under. The panel holds one field, so unlike a template-name
/// card it needs no nonce, and it can be confused with no chat identity.
pub(crate) const WISHLIST_COMMENT_PASTE_TARGET: &str = "panel:wishlist-comment";

pub(crate) const CHAT_SEARCH_PASTE_TARGET: &str = "panel:chat-search-query";
/// Where a paste into the one message field several selected chats share is
/// delivered: a field of its own, never any one chat's.
pub(crate) const SELECTED_CHATS_PASTE_TARGET: &str = "panel:selected-chats-message";
/// The most an app title may hold. It becomes one directory name under
/// `apps/`, so it is bounded like a chat's name rather than like a message.
pub(crate) const MAX_NEW_APP_TITLE_BYTES: usize = 120;
pub(crate) const MAX_NEW_APP_SLUG_BYTES: usize = 48;
/// Retry delay for a shared-settings publication. The look is
/// one `stat`; the settings file itself is read only when that says it has
/// been written since the last read.
pub(crate) const SHARED_SETTINGS_RETRY: Duration = Duration::from_secs(1);
/// Template publications are uncommon and shared by every Mutator window of
/// one repository. One directory `stat` a second makes them appear promptly
/// without putting filesystem work on every frame.
pub(crate) const CHAT_TEMPLATE_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// Debounce ceiling for saving template message edits (at most once per second while typing);
/// leaving the field saves immediately.
pub(crate) const TEMPLATE_MESSAGE_SAVE_DELAY: Duration = Duration::from_secs(1);
pub(crate) const MAX_CHAT_RENAME_BYTES: usize = MAX_CHAT_NAME_FILE_BYTES as usize;
/// What a chat's conversation says when typing or a paste would take its
/// name past [`MAX_CHAT_RENAME_BYTES`]. The person sees the name as text, so
/// the refusal says it is too long rather than counting bytes.
pub(crate) const CHAT_NAME_TOO_LONG_TYPED: &str =
    "That would make the chat name too long, so the typing was not added.";
pub(crate) const CHAT_NAME_TOO_LONG_PASTED: &str =
    "That would make the chat name too long, so the paste was not applied.";
pub(crate) const RESTART_PROBE_INTERVAL: Duration = Duration::from_secs(5);
/// How often a window re-asks which generation the desktop is running, and
/// which chats' landed work that generation already contains.
pub(crate) const ACTIVE_GENERATION_PROBE_INTERVAL: Duration = Duration::from_secs(5);
/// Chat-host results waiting for the window to take them in.
pub(crate) const MAX_FRONTEND_HOST_OPERATIONS: usize = 32;
/// How many chats' hosts the window talks to at once. Each chat's exchanges
/// go one at a time, so this many hosts can each be slow to answer before
/// another chat's exchange waits for a worker at all.
pub(crate) const HOST_OPERATION_WORKERS: usize = 16;
/// Per-chat queue cap: status checks and ledgered actions are coalesced, so only an unresponsive
/// host fills its own lane without blocking others.
pub(crate) const MAX_WAITING_HOST_OPERATIONS_PER_CHAT: usize = 16;
/// An exchange with a chat's host that kept what asked for it waiting this
/// long, in its chat's lane and at its host together, leaves a line in the
/// journal saying where the wait went.
pub(crate) const HOST_EXCHANGE_SLOW_AFTER: Duration = Duration::from_secs(1);
pub(crate) const MAX_FRONTEND_GUARDIAN_OPERATIONS: usize = 32;
/// Minimum delay between guardian recovery attempts for an invalidated
/// attachment. The guardian's pidfds announce exits; healthy attachments
/// own no recurring health check.
pub(crate) const CHAT_HOST_HEALTH_CHECK_INTERVAL: Duration = Duration::from_secs(5);
/// Starts the same generation-bundled application as a dedicated, read-only
/// viewer for one chat's guest screen. The capability to that exact chat host
/// travels over stdin and is accepted only by this closed child mode.
pub(crate) const VM_SCREEN_WINDOW_ARGUMENT: &str = "--seeddesk-vm-screen-window";
/// A link or Watch VM press is cheap and each result is a whole Wayland client.
/// Reap closed windows before applying this process-wide admission limit so
/// rapid clicks can never turn one Mutator window into an unbounded child farm.
pub(crate) const MAX_AUXILIARY_WINDOWS: usize = 8;
/// Delivers a captured comparison, a linked file, a retained message or a
/// frozen diagnostic snapshot to the registered Notepad application, read
/// only. This short-lived helper opens no Mutator window or persistent document.
pub(crate) const NOTEPAD_REVIEW_ARGUMENT: &str = "--seeddesk-notepad-review";
pub(crate) const MAX_FRONTEND_DRAFT_OPERATIONS: usize = 2;
/// What the empty Enter says in the conversation when every prepared model
/// count is zero. The opening stays exactly where it is so choosing a model
/// and pressing Enter again starts the same text.
pub(crate) const PREPARED_WITHOUT_MODEL: &str = "This chat cannot be started without a model. Add at least one model to the prepared opening, then press Enter again.";
pub(crate) const CHAT_HOST_RECOVERY_RETRY_INITIAL: Duration = Duration::from_millis(250);
pub(crate) const CHAT_HOST_RECOVERY_RETRY_MAX: Duration = Duration::from_secs(30);
pub(crate) const CHAT_HOST_RECOVERY_STABLE_WINDOW: Duration = Duration::from_secs(30);
pub(crate) const SHARED_SUBMISSION_RETRY_INITIAL: Duration = Duration::from_millis(250);
/// How many explicit chat-discovery requests a window may retain. Each
/// belongs to a press and is revisited on publication or retry readiness.
pub(crate) const MAX_AWAITED_CHATS: usize = 64;
pub(crate) const CHAT_PUBLICATION_RETRY_INTERVAL: Duration = Duration::from_secs(1);
/// Initial backoff after an unconfirmed host snapshot request. Successful
/// snapshots own no retry timer; subsequent failures back off further.
pub(crate) const HOST_SNAPSHOT_RETRY_INITIAL: Duration = Duration::from_secs(2);
/// Fallback ceiling for holding an unconfirmed VM control decision in UI; normal presses clear in
/// one snapshot round trip, preventing lost requests from sticking forever.
pub(crate) const VM_CONTROL_DECISION_HOLD: Duration = Duration::from_secs(5);
