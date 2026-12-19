use seeddesk_workflow::merge_manager_protocol::MAX_RETAINED_ACTIVITY_LINES;
use std::time::Duration;

/// What joins the pieces of a prepared opening into the one message a turn
/// is: the blank line that stood between their bubbles, so the agent reads
/// the task laid out the way it was written.
pub const PREPARED_OPENING_SEPARATOR: &str = "\n\n";

pub const MAX_QUEUED_MANAGER_EVENTS: usize = 64;
/// Caps events per feed message so initial replay bursts coalesce across bounded frame-loop polls
/// per turn without delaying individual live events.
pub const MANAGER_EVENTS_PER_FEED_MESSAGE: usize = 64;
/// Live window line cap for a running child (larger than the manager's mid-run replay buffer; full
/// bounded output lives in the activity's log file).
pub const MANAGER_CHILD_LINE_LIMIT: usize = 600;
pub const MANAGER_CHILD_RETAINED_BYTES: usize = 192 * 1024;
pub const MANAGER_CHILD_METADATA_BYTES: usize = 16 * 1024;
/// Caps concurrent per-entry child streams so a peer opening many unfinished streams cannot pin
/// them as non-removable and defeat other entry limits.
pub const MANAGER_ENTRY_CHILD_LIMIT: usize = 32;
pub const MANAGER_ENTRY_SEGMENT_LIMIT: usize = 512;
pub const MANAGER_ENTRY_RETAINED_BYTES: usize = 256 * 1024;
pub const MANAGER_NOTE_RETAINED_BYTES: usize = 192 * 1024;
pub const MANAGER_ENTRY_TITLE_BYTES: usize = 4 * 1024;
/// Evicts oldest entries only when exceeding 16 MB (never by age/count). Measured 18 days of
/// half-hourly runs at ~6 MB, leaving headroom for live watched runs
/// (`MANAGER_ENTRY_RETAINED_BYTES` each).
pub const MANAGER_MODEL_RETAINED_BYTES: usize = 16 * 1024 * 1024;
pub const MANAGER_BOOT_ID_BYTES: usize = 256;
/// Status text is drawn in the main event loop and survives until another
/// manager response replaces it. Keep that sentence bounded independently
/// of the complete queue snapshot.
pub const MANAGER_STATUS_TEXT_BYTES: usize = 16 * 1024;
/// A running validation's phase is drawn on every frame the manager's line
/// is. The gate names its phases in at most 256 characters.
pub const MANAGER_VALIDATION_PHASE_TEXT_BYTES: usize = 1024;
/// The real manager publishes a window no larger than this. Applying the
/// same bound again protects the UI thread from a corrupt or future peer that
/// sends a much larger decoded vector in one response.
pub const MANAGER_ACTIVITY_LINES_PER_FEED: usize = MAX_RETAINED_ACTIVITY_LINES;
pub const MANAGER_ACTIVITY_BYTES_PER_FEED: usize = MANAGER_CHILD_RETAINED_BYTES;
/// Bounds log reads to the last 4 MB (manager allows 16 MB per child, truncating the middle)
/// because run tails matter most.
pub const MANAGER_LOG_READ_BYTES: u64 = 4 * 1024 * 1024;
pub const MANAGER_DETAIL_LINE_LIMIT: usize = 4_096;
pub const MANAGER_DETAIL_LINE_BYTES: usize = 16 * 1024;
pub const MANAGER_DETAIL_RETAINED_BYTES: usize = 4 * 1024 * 1024;
pub const MANAGER_ACTION_TIMEOUT: Duration = Duration::from_secs(2);
/// Retry socket reads on Linux WouldBlock timeout instead of resending the action to avoid
/// concurrent requests.
pub const CANDIDATE_MANAGER_RESPONSE_READ_RETRIES: usize = 3;
/// Cooldown between uncompleted snapshot refreshes: cleared at once on reply, set above the
/// round-trip timeout to avoid duplicate fetches while staying below noticeable UI lag.
pub const MANAGER_SNAPSHOT_REFRESH_HOLD: Duration = Duration::from_secs(5);
pub const MANAGER_HEALTH_CHECK_INTERVAL: Duration = Duration::from_secs(5);
pub const MANAGER_RESTART_INITIAL_BACKOFF: Duration = Duration::from_secs(1);
pub const MANAGER_RESTART_MAX_BACKOFF: Duration = Duration::from_secs(30);
pub const MANAGER_HEALTH_FAILURE_LIMIT: u32 = 3;
pub const MANAGER_OWNER_STATUS_SCHEMA: u32 = 1;
pub const MANAGER_OWNER_RECORD_SCHEMA: u32 = 1;
