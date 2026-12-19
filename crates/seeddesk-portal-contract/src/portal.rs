//! Versioned portal policy messages; descriptions carry no live resources.
use anyhow::{bail, Context, Result};
use seeddesk_core::desktop_protocol::{DesktopCaptureCursorMode, DesktopCaptureSource};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const SCREENCAST_VERSION: u32 = 6;
// Pinned to v2: released GTK pickers require exact Screenshot/PickColor v2.
pub const SCREENSHOT_VERSION: u32 = 2;
pub const FILE_CHOOSER_VERSION: u32 = 4;
pub const PRINT_VERSION: u32 = 1;
pub const SOURCE_MONITOR: u32 = 1;
pub const SOURCE_WINDOW: u32 = 2;
pub const CURSOR_HIDDEN: u32 = 1;
pub const CURSOR_EMBEDDED: u32 = 2;
pub const PERSIST_NONE: u32 = 0;
/// Persistence until the person revokes it, the only mode remembered.
pub const PERSIST_UNTIL_REVOKED: u32 = 2;
/// A restore token's exact shape: 64 lowercase hexadecimal digits.
pub const RESTORE_TOKEN_BYTES: usize = 64;

#[must_use]
pub fn valid_restore_token(token: &str) -> bool {
    token.len() == RESTORE_TOKEN_BYTES
        && token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
/// Bounded helper-to-generation policy envelope version. Running portal helpers survive generation
/// reloads,
/// so incompatible revisions must retain this decoder or reject active migration—never reinterpret
/// old consent.
// New tagged call/reply variants are backward-compatible across desktop reloads (older generations
// reject only unknown ops).
// v2 added attended remote-desktop/input policy; v3 changed print shapes (layout and caller-vs-PDF
// rendering) so old helpers cannot default or reinterpret consent.
pub const POLICY_WIRE_VERSION: u32 = 3;
pub const PORTAL_FRAME_RATE: u32 = 30;
pub const MAX_PORTAL_REQUESTS: usize = 8;
pub const MAX_PORTAL_HANDLE_BYTES: usize = 255;
pub const MAX_FILE_CHOOSER_TEXT_BYTES: usize = 256;
pub const MAX_FILE_CHOOSER_PATH_BYTES: usize = 4_096;
pub const MAX_FILE_CHOOSER_FILTERS: usize = 16;
pub const MAX_FILE_CHOOSER_FILTER_RULES: usize = 32;
pub const MAX_FILE_CHOOSER_CHOICES: usize = 16;
pub const MAX_FILE_CHOOSER_CHOICE_OPTIONS: usize = 32;
pub const MAX_FILE_CHOOSER_OPTIONS: usize = 32;
pub const MAX_SAVE_FILE_NAMES: usize = 32;
/// Pool of independent connections; duping one PipeWire socket would interleave clients' protocol
/// bytes.
pub const MAX_PIPEWIRE_REMOTES: usize = 4;
pub const PORTAL_POLICY_TIMEOUT: Duration = Duration::from_secs(120);
/// 30-minute deadline for forgotten file-chooser prompts (vs 120s for direct decisions, since
/// browsing folders often exceeds 2m).
/// Answering, closing the window, caller exit, or desktop lock retires the request long before this
/// timeout.
pub const FILE_CHOOSER_POLICY_TIMEOUT: Duration = Duration::from_secs(30 * 60);
pub const PORTAL_TRANSPORT_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum PolicyCall {
    Wallpaper {
        request_handle: String,
        parent_window: String,
        target: WallpaperTarget,
        prepared_path: Vec<u8>,
    },
    FileChooserCapabilities,
    ChooseFilesPaged {
        request_handle: String,
        request: Box<FileChooserRequest>,
    },
    ResumeFileChooser {
        request_handle: String,
    },
    PullFileSelection {
        request_handle: String,
        transfer: String,
        page: usize,
        offset: usize,
    },
    FailFileSelection {
        request_handle: String,
        transfer: String,
        reason: Refusal,
    },
    CompleteFileSelection {
        request_handle: String,
        transfer: String,
    },
    ChoosePrint {
        request_handle: String,
        request: Box<PrintDialogRequest>,
    },
    CompletePrint {
        request_handle: String,
        parent_window: String,
    },
    /// Metadata for a job the scheduler already accepted; never submit work.
    RegisterAcceptedPrintJob {
        destination: String,
        id: u32,
    },
    ChooseFiles {
        request_handle: String,
        request: Box<FileChooserRequest>,
    },
    /// Revalidates the exact request after document mediation before emitting public success.
    /// Lock, launch exit, or cancellation clears the pending marker so capabilities prepared across
    /// those boundaries are dropped.
    CompleteFileChooser {
        request_handle: String,
    },
    CreateRemoteSession {
        request_handle: String,
        session_handle: String,
    },
    SelectDevices {
        request_handle: String,
        session_handle: String,
        devices: u32,
        persist_mode: u32,
        /// A key a remembered video-only approval handed this program earlier.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restore_token: Option<String>,
    },
    BeginInput {
        session_handle: String,
        input: u64,
    },
    CreateSession {
        request_handle: String,
        session_handle: String,
    },
    SelectSources {
        request_handle: String,
        session_handle: String,
        source_types: u32,
        multiple: bool,
        cursor_mode: u32,
        persist_mode: u32,
        /// Omitted when None so older generations only reject calls that actually supply a token.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restore_token: Option<String>,
    },
    Start {
        request_handle: String,
        session_handle: String,
    },
    BeginStream {
        session_handle: String,
        capture: u64,
    },
    Screenshot {
        request_handle: String,
        interactive: bool,
        target: u32,
    },
    WriteScreenshot {
        request_handle: String,
        capture: u64,
    },
    PickColor {
        request_handle: String,
        parent_window: String,
    },
    WriteColor {
        request_handle: String,
        capture: u64,
    },
    CompletePickColor {
        request_handle: String,
        capture: u64,
    },
    CancelRequest {
        request_handle: String,
    },
    CloseSession {
        session_handle: String,
    },
    /// The activated portal's private application bus ended. The broker adds
    /// the authenticated launch/process scope; no caller-supplied identity is
    /// needed or trusted.
    CloseApplication,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyRequestEnvelope {
    version: u32,
    call: PolicyCall,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    Cancelled,
    InvalidArgument,
    InvalidState,
    Unsupported,
    Limit,
    Locked,
    SourceGone,
    Transport,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureApproval {
    pub capture: u64,
    pub source: DesktopCaptureSource,
    pub cursor_mode: DesktopCaptureCursorMode,
    pub scale_percent: u32,
    pub frames_per_second: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum PolicyReply {
    FileChooserCapabilities {
        paged_selection: bool,
    },
    FileSelectionReady {
        transfer: String,
        selection: FileChooserSelection,
    },
    FileSelectionPage {
        transfer: String,
        page: usize,
        offset: usize,
        next_page: usize,
        next_offset: usize,
        paths: Vec<Vec<u8>>,
        replacing: Vec<Vec<u8>>,
        done: bool,
    },
    PrintChosen {
        printer: Box<seeddesk_printing::Printer>,
        options: seeddesk_printing::Options,
        #[serde(default)]
        render: PrintRenderOptions,
    },
    Accepted,
    Refused {
        reason: Refusal,
    },
    RemoteApproved {
        input: u64,
        devices: u32,
        capture: Option<Box<PolicyReply>>,
    },
    CaptureApproved {
        capture: u64,
        source: DesktopCaptureSource,
        cursor_mode: DesktopCaptureCursorMode,
        scale_percent: u32,
        frames_per_second: u32,
    },
    CapturesApproved {
        streams: Vec<CaptureApproval>,
    },
    /// A ScreenCast approval the desktop remembered for this program. The
    /// helper answers `approval` as usual and returns `restore_token`, the
    /// one key that may start the next session without asking.
    Remembered {
        restore_token: String,
        approval: Box<PolicyReply>,
    },
    ScreenshotApproved {
        capture: u64,
        source: DesktopCaptureSource,
        cursor_mode: DesktopCaptureCursorMode,
        scale_percent: u32,
    },
    StreamStarted {
        width: u32,
        height: u32,
    },
    ScreenshotWritten {
        width: u32,
        height: u32,
    },
    ColorApproved {
        capture: u64,
    },
    ColorWritten,
    FilesChosen {
        selection: FileChooserSelection,
    },
}

/// Layout returned by PreparePrint for caller-side rendering; never sent to CUPS as PDF transforms.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PrintRenderOptions {
    pub landscape: bool,
    pub pages: seeddesk_printing::PageSelection,
}
impl PrintRenderOptions {
    pub fn human_ranges(&self) -> String {
        self.range_text(0)
    }
    pub fn portal_ranges(&self) -> String {
        self.range_text(1)
    }
    fn range_text(&self, subtract: usize) -> String {
        match &self.pages {
            seeddesk_printing::PageSelection::All => String::new(),
            seeddesk_printing::PageSelection::Ranges(ranges) => ranges
                .iter()
                .map(|range| {
                    let (first, last) = (
                        range.first.saturating_sub(subtract),
                        range.last.saturating_sub(subtract),
                    );
                    if first == last {
                        first.to_string()
                    } else {
                        format!("{first}-{last}")
                    }
                })
                .collect::<Vec<_>>()
                .join(","),
        }
    }
    pub fn valid(&self) -> bool {
        match &self.pages {
            seeddesk_printing::PageSelection::All => true,
            seeddesk_printing::PageSelection::Ranges(ranges) => {
                !ranges.is_empty()
                    && ranges.iter().all(|range| {
                        range.first > 0
                            && range.last >= range.first
                            && range.last - 1 <= i32::MAX as usize
                    })
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrintDialogRequest {
    pub parent_window: String,
    pub title: String,
    pub modal: bool,
    pub printers: Vec<seeddesk_printing::Printer>,
    pub selected: usize,
    pub options: seeddesk_printing::Options,
    #[serde(default)]
    pub render: PrintRenderOptions,
    /// Only PreparePrint can ask the caller to change the PDF layout.
    #[serde(default)]
    pub can_render: bool,
}

/// The operation one standard FileChooser request asks the generation to
/// present. Every path remains raw Unix bytes until the public portal turns a
/// completed selection into a URI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum FileChooserKind {
    OpenFile { multiple: bool, directory: bool },
    SaveFile,
    SaveFiles { files: Vec<Vec<u8>> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileChooserFilterRule {
    /// Zero is a filename glob and one is a MIME type, matching the public ABI.
    pub kind: u32,
    pub pattern: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileChooserFilter {
    pub label: String,
    pub rules: Vec<FileChooserFilterRule>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileChooserChoice {
    pub id: String,
    pub label: String,
    pub options: Vec<(String, String)>,
    pub selected: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileChooserRequest {
    pub parent_window: String,
    pub title: String,
    pub accept_label: Option<String>,
    pub modal: bool,
    pub kind: FileChooserKind,
    pub filters: Vec<FileChooserFilter>,
    pub current_filter: Option<FileChooserFilter>,
    pub choices: Vec<FileChooserChoice>,
    pub current_folder: Option<Vec<u8>>,
    pub current_file: Option<Vec<u8>>,
    pub current_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileChooserSelection {
    pub paths: Vec<Vec<u8>>,
    pub choices: Vec<(String, String)>,
    pub current_filter: Option<FileChooserFilter>,
    /// Exact existing save paths approved via the visible overwrite prompt; never exposed in the
    /// public result.
    /// Approval is path-exact and cannot authorize a different path that appeared concurrently.
    pub overwrite_approved: Vec<Vec<u8>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WallpaperTarget {
    #[default]
    Background,
    Lockscreen,
    Both,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyReplyEnvelope {
    version: u32,
    reply: PolicyReply,
}

pub fn encode_policy_call(call: PolicyCall) -> Result<Vec<u8>> {
    serde_json::to_vec(&PolicyRequestEnvelope {
        version: POLICY_WIRE_VERSION,
        call,
    })
    .context("encode versioned desktop portal policy call")
}

pub fn decode_policy_call(body: &[u8]) -> Result<PolicyCall> {
    let envelope = serde_json::from_slice::<PolicyRequestEnvelope>(body)
        .context("decode versioned desktop portal policy call")?;
    if envelope.version != POLICY_WIRE_VERSION {
        bail!(
            "desktop portal policy version {} is not supported",
            envelope.version
        );
    }
    Ok(envelope.call)
}

pub fn encode_policy_reply(reply: PolicyReply) -> Result<Vec<u8>> {
    serde_json::to_vec(&PolicyReplyEnvelope {
        version: POLICY_WIRE_VERSION,
        reply,
    })
    .context("encode versioned desktop portal policy reply")
}

pub fn decode_policy_reply(body: &[u8]) -> Result<PolicyReply> {
    let envelope = serde_json::from_slice::<PolicyReplyEnvelope>(body)
        .context("decode versioned desktop portal policy reply")?;
    if envelope.version != POLICY_WIRE_VERSION {
        bail!(
            "desktop portal policy reply version {} is not supported",
            envelope.version
        );
    }
    Ok(envelope.reply)
}
