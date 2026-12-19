use super::*;
use smithay_client_toolkit::globals::ProvidesBoundGlobal;

/// Request for one chat's guest screen. Deliberately omits coordinates, keys, or application args
/// so the watcher window remains strictly read-only.
pub(crate) struct VmScreenRequest {
    pub(super) serial: u64,
    pub(super) chat: String,
    pub(super) host: GuardianHostedChatDescriptor,
    pub(super) appearance: WindowAppearance,
}

pub(crate) struct VmScreenResult {
    pub(super) serial: u64,
    pub(super) chat: String,
    pub(super) picture: Result<Thumbnail>,
}

/// Fetches and decodes guest screenshots off the UI thread: the host round trip waits on a busy
/// guest and PNG decode inflates ~1 MB of pixels, which would stall rendering.
pub(crate) fn spawn_vm_screen_worker(
    store: ChatStore,
    requests: Receiver<VmScreenRequest>,
    results: SyncSender<VmScreenResult>,
) -> Result<()> {
    thread::Builder::new()
        .name("mutator-vm-screen".to_owned())
        .spawn(move || {
            while let Ok(request) = requests.recv() {
                let VmScreenRequest {
                    serial,
                    chat,
                    host,
                    appearance,
                } = request;
                let picture = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    appearance.draw(|| read_vm_screen(&store, &host))
                }))
                .unwrap_or_else(|payload| {
                    Err(anyhow::anyhow!(
                        "reading the VM's screen panicked: {}",
                        mutator_panic_detail(payload.as_ref())
                    ))
                });
                if results
                    .send(VmScreenResult {
                        serial,
                        chat,
                        picture,
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .map(|_| ())
        .context("start the VM screen worker")
}

pub(crate) fn read_vm_screen(
    store: &ChatStore,
    host: &GuardianHostedChatDescriptor,
) -> Result<Thumbnail> {
    let response = chat_host_round_trip(
        store,
        host,
        uuid::Uuid::new_v4().hyphenated().to_string(),
        ChatHostWireCommand::VmScreen,
    )?;
    let Some(ChatHostWirePayload::VmScreen { image_png_base64 }) = response.payload else {
        bail!(
            "{}",
            response
                .error
                .unwrap_or_else(|| "this chat said nothing about its VM's screen".to_owned())
        );
    };
    let png = vm_bridge::decode_base64(&image_png_base64)
        .context("read the picture this chat's VM sent")?;
    // Shares PICTURE_DECODE_LOCK with pasted-image decoding to avoid doubling peak transient memory
    // (compressed stream + filtered rows + finished pixels).
    let _decode = PICTURE_DECODE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    decode_png(&png, CHAT_PICTURE_DECODE_LIMITS).context("draw the picture this chat's VM sent")
}

pub(crate) fn read_full_transcript_picture(path: &Path, area: (u32, u32)) -> Result<Thumbnail> {
    let (_, bytes) = read_transcript_picture_file(path)?;
    decode_full_picture(&bytes, area)
}

/// A linked file is ordinary readable content, rather than a private chat
/// attachment. Read only regular files, without waiting on a named pipe, and
/// identify the image by its bytes before decoding or offering it to Copy.
pub(super) fn read_picture_file(
    path: &Path,
    linked: bool,
) -> Result<(&'static ClipboardImageKind, Vec<u8>)> {
    if !linked {
        return read_transcript_picture_file(path);
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .with_context(|| format!("open picture {}", path.display()))?;
    ensure!(
        file.metadata()?.is_file(),
        "the picture is not a regular file"
    );
    let bytes = read_content_bytes(file).context("read the linked picture")?;
    let kind = CLIPBOARD_IMAGE_KINDS
        .iter()
        .find(|kind| bytes.starts_with(kind.signature))
        .context("the linked file is not a PNG, JPEG or GIF picture")?;
    Ok((kind, bytes))
}

pub(super) fn read_full_picture(path: &Path, linked: bool, area: (u32, u32)) -> Result<Thumbnail> {
    if !linked {
        return read_full_transcript_picture(path, area);
    }
    let (kind, bytes) = read_picture_file(path, linked)?;
    let bytes = if kind.mime_type == "image/png" {
        bytes
    } else {
        convert_chat_picture_to_png(&bytes)?
    };
    decode_full_picture(&bytes, area)
}

fn decode_full_picture(bytes: &[u8], area: (u32, u32)) -> Result<Thumbnail> {
    let _decode = PICTURE_DECODE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::ui::paint::resample_png_rows(bytes, CHAT_PICTURE_DECODE_LIMITS, |width, height| {
        let (fitted_width, fitted_height) = crate::fitted_size(
            width,
            height,
            area.0.min(i32::MAX as u32) as i32,
            area.1.min(i32::MAX as u32) as i32,
        )?;
        Ok((
            width.min(fitted_width as u32),
            height.min(fitted_height as u32),
        ))
    })
    .context("draw the complete picture")
}

/// A line suffix explicitly asks for the text, including line one.
/// Whole-file links with ordinary image suffixes use the picture viewer;
/// decoding subsequently verifies their actual format.
pub(super) fn is_picture_file_link(request: &FileReviewRequest) -> bool {
    request.line.is_none()
        && request
            .path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|extension| {
                ["png", "jpg", "jpeg", "gif"]
                    .iter()
                    .any(|supported| extension.eq_ignore_ascii_case(supported))
            })
}

/// The independent viewer and the exact chat-host capability it can ask for
/// pictures. Nothing else in the child needs or receives this capability.
pub(crate) struct VmScreenWindow {
    pub(super) host: GuardianHostedChatDescriptor,
    pub(super) panel: VmScreenPanel,
}

impl VmScreenWindow {
    pub(super) fn opened(request: VmScreenWindowRequest) -> Self {
        Self {
            host: request.host,
            panel: VmScreenPanel::opened(request.chat, request.title),
        }
    }
}

pub(crate) struct VmScreenPanel {
    pub(super) chat: String,
    pub(crate) title: String,
    pub(crate) picture: Option<(Thumbnail, Instant)>,
    /// Why the newest request came back with no picture, while it did. It is
    /// kept beside the last picture rather than instead of it: a guest busy
    /// with the agent's work is still worth looking at as it last was.
    pub(crate) failure: Option<String>,
    /// The request now in flight, so exactly one ever is. A window that asked
    /// again before the last answer arrived would queue pictures behind the
    /// agent's own calls on the one guest.
    pub(super) in_flight: Option<u64>,
    pub(super) next_request: Instant,
    /// Cached overlay notice for change detection: lets the window redraw when a frame turns stale
    /// even if nothing else changed.
    pub(crate) status: Option<String>,
}

impl VmScreenPanel {
    pub(crate) fn opened(chat: String, title: String) -> Self {
        let mut panel = Self {
            chat,
            title,
            picture: None,
            failure: None,
            in_flight: None,
            next_request: seeddesk_core::clock::behaviour(),
            status: None,
        };
        panel.status = panel.derived_status(seeddesk_core::clock::behaviour());
        panel
    }

    /// Derives the overlay notice (compared against Self::status for redraw): shows staleness past
    /// VM_SCREEN_STALE_AFTER because an idle desktop looks identical to a frozen stream.
    pub(crate) fn derived_status(&self, now: Instant) -> Option<String> {
        if let Some(failure) = &self.failure {
            return Some(failure.clone());
        }
        let Some((_, arrived)) = &self.picture else {
            return Some("Waiting for the first picture of this VM's screen…".to_owned());
        };
        let age = now.saturating_duration_since(*arrived);
        (age >= VM_SCREEN_STALE_AFTER)
            .then(|| format!("The VM last sent a picture {}.", vm_screen_age_phrase(age)))
    }
}

const OPEN_DIRECTORY_SERVICE_VERSION: u32 = 1;
const OPEN_DIRECTORY_SERVICE_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Serialize)]
#[serde(deny_unknown_fields)]
struct OpenDirectoryRequest<'a> {
    service: &'static str,
    version: u32,
    path: &'a [u8],
}

#[derive(Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
enum OpenDirectoryReply {
    Opened { version: u32 },
    Unavailable { version: u32, reason: String },
}

/// Delegates opening `path` to the desktop service (which authenticates the Mutator launch and
/// resolves File Explorer via the active app catalog) instead of spawning an app directly.
#[cfg(test)]
pub(crate) fn open_directory_in_file_explorer(path: &Path) -> Result<()> {
    open_directory_in_file_explorer_cancellable(path, &AtomicBool::new(false))
}

pub(super) fn open_directory_in_file_explorer_cancellable(
    path: &Path,
    cancelled: &AtomicBool,
) -> Result<()> {
    let uid = fs::metadata("/proc/self")
        .context("identify the Mutator user")?
        .uid();
    let socket = seeddesk_core::desktop_service::socket_path(uid);
    open_directory_in_file_explorer_with_cancel(path, cancelled, |body| {
        seeddesk_core::desktop_service::call_cancellable(
            &socket,
            body,
            None,
            None,
            crate::host_pressure::dilated(OPEN_DIRECTORY_SERVICE_TIMEOUT),
            cancelled,
        )
    })
}

#[cfg(test)]
fn open_directory_in_file_explorer_with(
    path: &Path,
    call: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<()> {
    open_directory_in_file_explorer_with_cancel(path, &AtomicBool::new(false), call)
}

fn open_directory_in_file_explorer_with_cancel(
    path: &Path,
    cancelled: &AtomicBool,
    call: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<()> {
    ensure!(
        !cancelled.load(Ordering::Acquire),
        "Folder opening was cancelled."
    );
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect worktree {}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        bail!("{} is not a directory", path.display());
    }
    ensure!(
        !cancelled.load(Ordering::Acquire),
        "Folder opening was cancelled."
    );
    let request = serde_json::to_vec(&OpenDirectoryRequest {
        service: "open_directory",
        version: OPEN_DIRECTORY_SERVICE_VERSION,
        path: path.as_os_str().as_bytes(),
    })
    .context("prepare the File Explorer request")?;
    let answer = call(&request).context("ask the desktop to open File Explorer")?;
    let reply = serde_json::from_slice::<OpenDirectoryReply>(&answer)
        .context("read the desktop's File Explorer answer")?;
    match reply {
        OpenDirectoryReply::Opened {
            version: OPEN_DIRECTORY_SERVICE_VERSION,
        } => Ok(()),
        OpenDirectoryReply::Unavailable {
            version: OPEN_DIRECTORY_SERVICE_VERSION,
            reason,
        } => bail!("{reason}"),
        OpenDirectoryReply::Opened { version }
        | OpenDirectoryReply::Unavailable { version, .. } => bail!(
            "the Mutator and desktop do not agree about opening folders (answer version {version})"
        ),
    }
}

const REVEAL_ITEM_SERVICE_VERSION: u32 = 1;
const REVEAL_ITEM_SERVICE_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Serialize)]
#[serde(deny_unknown_fields)]
struct RevealItemRequest<'a> {
    service: &'static str,
    version: u32,
    path: &'a [u8],
    startup_id: &'a str,
}

#[derive(Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
enum RevealItemReply {
    Shown { version: u32 },
    Unavailable { version: u32, reason: String },
}

/// Selects `path` in File Explorer (moving an existing window or starting one) without opening the
/// file; `activation` forwards the press token to raise it.
pub(crate) fn reveal_in_file_explorer(path: &Path, activation: Option<&str>) -> Result<()> {
    let uid = fs::metadata("/proc/self")
        .context("identify the Mutator user")?
        .uid();
    let socket = seeddesk_core::desktop_service::socket_path(uid);
    reveal_in_file_explorer_with(path, activation, |body| {
        seeddesk_core::desktop_service::call(
            &socket,
            body,
            None,
            None,
            crate::host_pressure::dilated(REVEAL_ITEM_SERVICE_TIMEOUT),
        )
    })
}

fn reveal_in_file_explorer_with(
    path: &Path,
    activation: Option<&str>,
    call: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<()> {
    ensure!(
        path.is_absolute(),
        "{} is not an absolute path",
        path.display()
    );
    let request = serde_json::to_vec(&RevealItemRequest {
        service: "reveal_item",
        version: REVEAL_ITEM_SERVICE_VERSION,
        path: path.as_os_str().as_bytes(),
        startup_id: activation.unwrap_or_default(),
    })
    .context("prepare the File Explorer request")?;
    let answer = call(&request).context("ask the desktop to show the file in File Explorer")?;
    let reply = serde_json::from_slice::<RevealItemReply>(&answer).context(
        "this desktop cannot show files in File Explorer yet. Restart SeedDesk, then try again",
    )?;
    match reply {
        RevealItemReply::Shown {
            version: REVEAL_ITEM_SERVICE_VERSION,
        } => Ok(()),
        RevealItemReply::Unavailable {
            version: REVEAL_ITEM_SERVICE_VERSION,
            reason,
        } => bail!("{reason}"),
        RevealItemReply::Shown { version } | RevealItemReply::Unavailable { version, .. } => bail!(
            "the Mutator and desktop do not agree about showing files (answer version {version})"
        ),
    }
}

const OPEN_TERMINAL_SERVICE_VERSION: u32 = 1;
const OPEN_TERMINAL_SERVICE_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Serialize)]
#[serde(deny_unknown_fields)]
struct OpenTerminalRequest<'a> {
    service: &'static str,
    version: u32,
    path: &'a [u8],
    command: Vec<&'a [u8]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    purpose: Option<&'static str>,
}

/// Identifies terminal purpose at request time (cannot be inferred from command later): SeedTerm
/// gives Agent tabs a marked cgroup so Test Jobs tracks detached work without user tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TerminalPurpose {
    Agent,
}

impl TerminalPurpose {
    fn word(self) -> &'static str {
        match self {
            Self::Agent => "agent",
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
enum OpenTerminalReply {
    Opened { version: u32 },
    Unavailable { version: u32, reason: String },
}

/// Asks the desktop service (which authenticates Mutator and resolves SeedTerm via the app catalog)
/// to run `command` as an exact argv in `directory` for `purpose`.
pub(crate) fn run_in_seedterm(
    directory: &Path,
    command: &[String],
    purpose: TerminalPurpose,
) -> Result<()> {
    let uid = fs::metadata("/proc/self")
        .context("identify the Mutator user")?
        .uid();
    let socket = seeddesk_core::desktop_service::socket_path(uid);
    run_in_seedterm_with(directory, command, purpose, |body| {
        seeddesk_core::desktop_service::call(
            &socket,
            body,
            None,
            None,
            crate::host_pressure::dilated(OPEN_TERMINAL_SERVICE_TIMEOUT),
        )
    })
}

fn run_in_seedterm_with(
    directory: &Path,
    command: &[String],
    purpose: TerminalPurpose,
    call: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<()> {
    let request = serde_json::to_vec(&OpenTerminalRequest {
        service: "open_terminal",
        version: OPEN_TERMINAL_SERVICE_VERSION,
        path: directory.as_os_str().as_bytes(),
        command: command.iter().map(String::as_bytes).collect(),
        purpose: Some(purpose.word()),
    })
    .context("prepare the SeedTerm request")?;
    let answer = call(&request).context("ask the desktop to open SeedTerm")?;
    let reply = serde_json::from_slice::<OpenTerminalReply>(&answer)
        .context("read the desktop's SeedTerm answer")?;
    match reply {
        OpenTerminalReply::Opened {
            version: OPEN_TERMINAL_SERVICE_VERSION,
        } => Ok(()),
        OpenTerminalReply::Unavailable {
            version: OPEN_TERMINAL_SERVICE_VERSION,
            reason,
        } => bail!("{reason}"),
        OpenTerminalReply::Opened { version } | OpenTerminalReply::Unavailable { version, .. } => {
            bail!(
                "the Mutator and desktop do not agree about opening terminals (answer version {version})"
            )
        }
    }
}

const SAVE_FILE_SERVICE_VERSION: u32 = 1;
/// A person choosing where to save takes as long as they take. The desktop
/// waits as long for a program's own file question.
const SAVE_FILE_SERVICE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

pub(crate) struct SaveQuestion<'a> {
    pub(crate) title: &'a str,
    pub(crate) accept: &'a str,
    /// The folder the window opens in, or else the home folder.
    pub(crate) folder: Option<&'a Path>,
    pub(crate) name: &'a str,
    /// The kind of file being saved, as its label and filename patterns such
    /// as `*.zip`. A name typed without one of its extensions is given it.
    pub(crate) kind: (&'a str, &'a [&'a str]),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SaveDestination {
    pub(crate) file: PathBuf,
    /// The person was told a file of that name is already there and agreed
    /// to replace it. Without this, nothing there may be replaced.
    pub(crate) replace: bool,
}

#[derive(Serialize)]
#[serde(deny_unknown_fields)]
struct SaveFileRequest<'a> {
    service: &'static str,
    version: u32,
    title: &'a str,
    accept: &'a str,
    folder: &'a [u8],
    name: &'a str,
    filters: [SaveFileFilter<'a>; 1],
}

#[derive(Serialize)]
#[serde(deny_unknown_fields)]
struct SaveFileFilter<'a> {
    label: &'a str,
    patterns: &'a [&'a str],
}

#[derive(Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
enum SaveFileReply {
    Chosen {
        version: u32,
        file: Vec<u8>,
        replace: bool,
    },
    Cancelled {
        version: u32,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

/// Blocks on File Explorer's Save As dialog (never run on the UI thread); returns None if closed
/// without saving, and only that File Explorer window may answer.
pub(crate) fn choose_where_to_save_in_file_explorer(
    question: &SaveQuestion<'_>,
) -> Result<Option<SaveDestination>> {
    let uid = fs::metadata("/proc/self")
        .context("identify the Mutator user")?
        .uid();
    let socket = seeddesk_core::desktop_service::socket_path(uid);
    choose_where_to_save_in_file_explorer_with(question, |body| {
        seeddesk_core::desktop_service::call(&socket, body, None, None, SAVE_FILE_SERVICE_TIMEOUT)
    })
}

fn choose_where_to_save_in_file_explorer_with(
    question: &SaveQuestion<'_>,
    call: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<Option<SaveDestination>> {
    let (label, patterns) = question.kind;
    let request = serde_json::to_vec(&SaveFileRequest {
        service: "save_file",
        version: SAVE_FILE_SERVICE_VERSION,
        title: question.title,
        accept: question.accept,
        folder: question
            .folder
            .map_or(&[][..], |folder| folder.as_os_str().as_bytes()),
        name: question.name,
        filters: [SaveFileFilter { label, patterns }],
    })
    .context("prepare the save question")?;
    let answer = call(&request).context("ask the desktop to open File Explorer")?;
    let Ok(reply) = serde_json::from_slice::<SaveFileReply>(&answer) else {
        bail!("This desktop cannot open File Explorer to choose where to save yet. Restart SeedDesk, then try again.");
    };
    match reply {
        SaveFileReply::Chosen {
            version: SAVE_FILE_SERVICE_VERSION,
            file,
            replace,
        } => {
            let file = PathBuf::from(OsString::from_vec(file));
            ensure!(
                file.is_absolute() && file.file_name().is_some(),
                "the desktop answered with a file that is not a full path"
            );
            Ok(Some(SaveDestination { file, replace }))
        }
        SaveFileReply::Cancelled {
            version: SAVE_FILE_SERVICE_VERSION,
        } => Ok(None),
        SaveFileReply::Unavailable {
            version: SAVE_FILE_SERVICE_VERSION,
            reason,
        } => bail!("{reason}"),
        SaveFileReply::Chosen { version, .. }
        | SaveFileReply::Cancelled { version }
        | SaveFileReply::Unavailable { version, .. } => bail!(
            "the Mutator and desktop do not agree about saving files (answer version {version})"
        ),
    }
}

#[cfg(test)]
mod save_file_tests {
    use super::*;

    fn question<'a>(folder: Option<&'a Path>) -> SaveQuestion<'a> {
        SaveQuestion {
            title: "Save the backup",
            accept: "Save",
            folder,
            name: "backup.zip",
            kind: ("Zip archives", &["*.zip"]),
        }
    }

    #[test]
    fn the_save_question_is_sent_whole_and_its_answer_read_back() {
        let start = tempfile::tempdir().unwrap();
        let mut request = Vec::new();
        let chosen = choose_where_to_save_in_file_explorer_with(&question(Some(start.path())), |body| {
            request.extend_from_slice(body);
            Ok(br#"{"result":"chosen","version":1,"file":[47,98,47,120,46,122,105,112],"replace":true}"#
                .to_vec())
        })
        .unwrap();
        assert_eq!(
            chosen,
            Some(SaveDestination {
                file: PathBuf::from("/b/x.zip"),
                replace: true,
            })
        );
        let request = serde_json::from_slice::<serde_json::Value>(&request).unwrap();
        assert_eq!(request["service"], "save_file");
        assert_eq!(request["version"], SAVE_FILE_SERVICE_VERSION);
        assert_eq!(request["title"], "Save the backup");
        assert_eq!(request["accept"], "Save");
        assert_eq!(request["name"], "backup.zip");
        assert_eq!(
            request["filters"],
            serde_json::json!([{"label": "Zip archives", "patterns": ["*.zip"]}])
        );
        assert_eq!(
            request["folder"],
            serde_json::Value::Array(
                start
                    .path()
                    .as_os_str()
                    .as_bytes()
                    .iter()
                    .map(|byte| serde_json::Value::from(*byte))
                    .collect()
            )
        );
    }

    #[test]
    fn a_closed_question_saves_nothing_and_a_refusal_says_why() {
        let ask = |answer: &'static [u8]| {
            choose_where_to_save_in_file_explorer_with(&question(None), |body| {
                let request = serde_json::from_slice::<serde_json::Value>(body).unwrap();
                assert_eq!(request["folder"], serde_json::json!([]));
                Ok(answer.to_vec())
            })
        };
        assert_eq!(ask(br#"{"result":"cancelled","version":1}"#).unwrap(), None);
        assert_eq!(
            ask(br#"{"result":"unavailable","version":1,"reason":"The desktop is locked."}"#)
                .unwrap_err()
                .to_string(),
            "The desktop is locked."
        );
        assert!(ask(br#"{"result":"chosen","version":1,"file":[98],"replace":false}"#).is_err());
        assert!(ask(br#"{"result":"chosen","version":1,"file":[47],"replace":false}"#).is_err());
        // The desktop before this one answered a folder; one still running
        // does not know the question at all.
        assert!(ask(br#"{"result":"chosen","version":1,"folder":[47,98]}"#).is_err());
        assert!(ask(br#"{"outcome":"refused","reason":"invalid_argument"}"#)
            .unwrap_err()
            .to_string()
            .starts_with("This desktop cannot open File Explorer to choose where to save yet."));
    }
}

#[cfg(test)]
mod open_directory_tests {
    use super::*;

    #[test]
    fn a_worktree_is_sent_as_an_exact_file_explorer_request() {
        let worktree = tempfile::tempdir().unwrap();
        let mut request = Vec::new();
        open_directory_in_file_explorer_with(worktree.path(), |body| {
            request.extend_from_slice(body);
            Ok(br#"{"result":"opened","version":1}"#.to_vec())
        })
        .unwrap();

        let request = serde_json::from_slice::<serde_json::Value>(&request).unwrap();
        assert_eq!(request["service"], "open_directory");
        assert_eq!(request["version"], OPEN_DIRECTORY_SERVICE_VERSION);
        assert_eq!(
            request["path"],
            serde_json::Value::Array(
                worktree
                    .path()
                    .as_os_str()
                    .as_bytes()
                    .iter()
                    .map(|byte| serde_json::Value::from(*byte))
                    .collect()
            )
        );
    }

    #[test]
    fn cancelled_directory_requests_never_dispatch_the_desktop_exchange() {
        let worktree = tempfile::tempdir().unwrap();
        let cancelled = AtomicBool::new(true);
        assert!(
            open_directory_in_file_explorer_with_cancel(worktree.path(), &cancelled, |_| {
                panic!("a cancelled launch reached the desktop")
            })
            .is_err()
        );
        cancelled.store(false, Ordering::Release);
        let link = worktree.path().join("link");
        std::os::unix::fs::symlink(worktree.path(), &link).unwrap();
        assert!(
            open_directory_in_file_explorer_with_cancel(&link, &cancelled, |_| {
                panic!("a symlink reached the desktop")
            })
            .is_err()
        );
    }

    #[test]
    fn the_desktops_file_explorer_refusal_reaches_the_mutator() {
        let worktree = tempfile::tempdir().unwrap();
        let error = open_directory_in_file_explorer_with(worktree.path(), |_| {
            Ok(
                br#"{"result":"unavailable","version":1,"reason":"File Explorer is unavailable."}"#
                    .to_vec(),
            )
        })
        .unwrap_err()
        .to_string();
        assert_eq!(error, "File Explorer is unavailable.");
    }

    #[test]
    fn a_file_link_is_sent_as_an_exact_file_explorer_selection() {
        let mut request = Vec::new();
        let path = Path::new(OsStr::from_bytes(b"/home/seedtest/Wurzel/caf\xe9.mp4"));
        reveal_in_file_explorer_with(path, Some("token-1"), |body| {
            request.extend_from_slice(body);
            Ok(br#"{"result":"shown","version":1}"#.to_vec())
        })
        .unwrap();
        let request = serde_json::from_slice::<serde_json::Value>(&request).unwrap();
        assert_eq!(request["service"], "reveal_item");
        assert_eq!(request["version"], REVEAL_ITEM_SERVICE_VERSION);
        assert_eq!(request["startup_id"], "token-1");
        assert_eq!(
            request["path"],
            serde_json::Value::Array(
                path.as_os_str()
                    .as_bytes()
                    .iter()
                    .map(|byte| serde_json::Value::from(*byte))
                    .collect()
            )
        );

        let error = reveal_in_file_explorer_with(path, None, |_| {
            Ok(
                br#"{"result":"unavailable","version":1,"reason":"File Explorer is unavailable."}"#
                    .to_vec(),
            )
        })
        .unwrap_err()
        .to_string();
        assert_eq!(error, "File Explorer is unavailable.");

        // A desktop from before this service answers something else.
        let error = format!(
            "{:#}",
            reveal_in_file_explorer_with(path, None, |_| {
                Ok(br#"{"result":"unsupported"}"#.to_vec())
            })
            .unwrap_err()
        );
        assert!(error.contains("Restart SeedDesk"), "{error}");
        assert!(
            reveal_in_file_explorer_with(Path::new("relative.mp4"), None, |_| {
                panic!("a relative path reached the desktop")
            })
            .is_err()
        );
    }

    #[test]
    fn only_text_file_links_are_read_for_notepad() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            seeddesk_atomic_file::write(&path, bytes).unwrap();
            path
        };
        assert_eq!(
            read_file_link(&write("notes.txt", "Grüße\n".as_bytes())).unwrap(),
            FileLinkContent::Text("Grüße\n".to_owned())
        );
        assert_eq!(
            read_file_link(&write("empty.txt", b"")).unwrap(),
            FileLinkContent::Text(String::new())
        );
        assert_eq!(
            read_file_link(&write("video.mp4", b"\0\0\0\x18ftypmp42")).unwrap(),
            FileLinkContent::Other
        );
        assert_eq!(
            read_file_link(&write("latin1.txt", b"caf\xe9")).unwrap(),
            FileLinkContent::Other
        );
        assert_eq!(read_file_link(dir.path()).unwrap(), FileLinkContent::Other);

        // A character the probe cuts in half is still text.
        let probe = FILE_LINK_TEXT_PROBE_BYTES as usize;
        let mut long = "a".repeat(probe - 1);
        long.push_str("ü and more");
        assert_eq!(
            read_file_link(&write("long.txt", long.as_bytes())).unwrap(),
            FileLinkContent::Text(long)
        );
        // Text that stops being text after the probe is not text either.
        let mut late = vec![b'a'; probe + 10];
        late.push(0xff);
        assert_eq!(
            read_file_link(&write("late.bin", &late)).unwrap(),
            FileLinkContent::Other
        );

        let fifo = dir.path().join("pipe");
        let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(
            format!("{:#}", read_file_link(&fifo).unwrap_err()).contains("is not a regular file")
        );
        assert!(read_file_link(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn a_cli_is_sent_to_seedterm_as_an_exact_folder_and_argument_vector() {
        let command = [
            "/usr/bin/env".to_owned(),
            "CLAUDE_CONFIG_DIR=/home/seedtest/.claude/seeddesk-accounts/one two".to_owned(),
            "/home/seedtest/.local/bin/claude".to_owned(),
        ];
        let bytes = |text: &[u8]| {
            serde_json::Value::Array(
                text.iter()
                    .map(|byte| serde_json::Value::from(*byte))
                    .collect(),
            )
        };
        let mut request = Vec::new();
        run_in_seedterm_with(
            Path::new("/home/seedtest/SeedDesk"),
            &command,
            TerminalPurpose::Agent,
            |body| {
                request.extend_from_slice(body);
                Ok(br#"{"result":"opened","version":1}"#.to_vec())
            },
        )
        .unwrap();

        let request = serde_json::from_slice::<serde_json::Value>(&request).unwrap();
        assert_eq!(request["service"], "open_terminal");
        assert_eq!(request["version"], OPEN_TERMINAL_SERVICE_VERSION);
        assert_eq!(request["path"], bytes(b"/home/seedtest/SeedDesk"));
        assert_eq!(
            request["command"],
            serde_json::Value::Array(
                command
                    .iter()
                    .map(|argument| bytes(argument.as_bytes()))
                    .collect()
            )
        );
        assert_eq!(request["purpose"], "agent");
    }

    #[test]
    fn the_desktops_seedterm_refusal_reaches_the_mutator() {
        let error = run_in_seedterm_with(Path::new("/home/seedtest"), &["/usr/bin/true".to_owned()], TerminalPurpose::Agent, |_| {
            Ok(
                br#"{"result":"unavailable","version":1,"reason":"SeedTerm is not available to open this."}"#
                    .to_vec(),
            )
        })
        .unwrap_err()
        .to_string();
        assert_eq!(error, "SeedTerm is not available to open this.");
    }

    #[test]
    fn the_desktops_answer_about_a_web_address_reaches_the_mutator() {
        let request = web_address_request("https://example.com/", None).unwrap();
        let mut sent = None;
        open_web_address_with(&request, |body| {
            sent = Some(body.to_vec());
            Ok(br#"{"result":"opened","version":1}"#.to_vec())
        })
        .unwrap();
        assert_eq!(sent.as_deref(), Some(request.as_slice()));

        let refused = open_web_address_with(&request, |_| {
            Ok(
                br#"{"result":"unavailable","version":1,"reason":"No display is available."}"#
                    .to_vec(),
            )
        })
        .unwrap_err()
        .to_string();
        assert_eq!(refused, "No display is available.");

        let newer = open_web_address_with(&request, |_| {
            Ok(br#"{"result":"opened","version":2}"#.to_vec())
        })
        .unwrap_err()
        .to_string();
        assert!(newer.contains("do not agree"), "{newer}");

        let unreachable = format!(
            "{:#}",
            open_web_address_with(&request, |_| anyhow::bail!("no desktop")).unwrap_err()
        );
        assert!(
            !unreachable.contains("example.com"),
            "the address is the reader's own and stays out of failure text: {unreachable}"
        );
    }
}

const OPEN_WEB_ADDRESS_SERVICE_VERSION: u32 = 1;
const OPEN_WEB_ADDRESS_SERVICE_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Serialize)]
#[serde(deny_unknown_fields)]
struct OpenWebAddressRequest<'a> {
    service: &'static str,
    version: u32,
    address: &'a str,
    activation_token: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
enum OpenWebAddressReply {
    Opened { version: u32 },
    Unavailable { version: u32, reason: String },
}

/// Builds a browser-open request for the desktop (never spawn directly: Mutator lacks the keyring
/// bus bridge, causing Chromium to delete keyring cookies). Validates the URL here, passes it whole
/// without shell/scheme overrides, and forwards the activation token.
pub(crate) fn web_address_request(
    address: &str,
    activation_token: Option<&str>,
) -> Result<Vec<u8>> {
    if !markdown::is_web_address(address) {
        bail!("only http and https addresses are opened");
    }
    serde_json::to_vec(&OpenWebAddressRequest {
        service: "open_web_address",
        version: OPEN_WEB_ADDRESS_SERVICE_VERSION,
        address,
        activation_token: activation_token.filter(|token| crate::valid_activation_token(token)),
    })
    .context("prepare the request to open the web address")
}

fn ask_desktop_to_open_web_address(request: &[u8]) -> Result<()> {
    let uid = fs::metadata("/proc/self")
        .context("identify the Mutator user")?
        .uid();
    let socket = seeddesk_core::desktop_service::socket_path(uid);
    open_web_address_with(request, |body| {
        seeddesk_core::desktop_service::call(
            &socket,
            body,
            None,
            None,
            crate::host_pressure::dilated(OPEN_WEB_ADDRESS_SERVICE_TIMEOUT),
        )
    })
}

fn open_web_address_with(
    request: &[u8],
    call: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<()> {
    // The address is the reader's own content and must not reach a log
    // through a failure message, so the browser is named and it is not.
    let answer = call(request).context("ask the desktop to open the default browser")?;
    let reply = serde_json::from_slice::<OpenWebAddressReply>(&answer)
        .context("read the desktop's answer about the default browser")?;
    match reply {
        OpenWebAddressReply::Opened {
            version: OPEN_WEB_ADDRESS_SERVICE_VERSION,
        } => Ok(()),
        OpenWebAddressReply::Unavailable {
            version: OPEN_WEB_ADDRESS_SERVICE_VERSION,
            reason,
        } => bail!("{reason}"),
        OpenWebAddressReply::Opened { version }
        | OpenWebAddressReply::Unavailable { version, .. } => bail!(
            "the Mutator and desktop do not agree about opening web addresses (answer version {version})"
        ),
    }
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenedWebAddress {
    pub(crate) address: String,
    pub(crate) activation_token: Option<String>,
}

#[cfg(test)]
thread_local! {
    /// Thread-local capture of web-open requests in tests so tests verify requests without
    /// launching a real browser.
    pub(crate) static OPENED_WEB_ADDRESSES: std::cell::RefCell<Vec<OpenedWebAddress>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
fn web_address_kept_by_test(request: &[u8]) -> bool {
    let request = serde_json::from_slice::<serde_json::Value>(request)
        .expect("the request to open a web address is JSON");
    assert_eq!(
        request["service"], "open_web_address",
        "a web address is opened only by asking the desktop"
    );
    let opened = OpenedWebAddress {
        address: request["address"]
            .as_str()
            .expect("the request names its address")
            .to_owned(),
        activation_token: request["activation_token"].as_str().map(str::to_owned),
    };
    OPENED_WEB_ADDRESSES.with(|kept| kept.borrow_mut().push(opened));
    true
}

#[cfg(not(test))]
fn web_address_kept_by_test(_: &[u8]) -> bool {
    false
}

pub(crate) struct SelectionVmControl {
    pub(crate) view: VmControlView,
    pub(super) chats: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VmControlView {
    pub(crate) label: String,
    pub(crate) color: Color,
    pub(super) action: Option<VmControlActionWire>,
    /// True while awaiting host confirmation of an already-taken decision; disables presses to
    /// avoid sending duplicate requests.
    pub(super) decided: bool,
    pub(crate) status: Option<String>,
}

/// Archived chats are excluded because archiving releases the VM and the host refuses VM requests
/// on archived chats.
pub(crate) const fn vm_control_is_offered_for(chat_controls_offered: bool, archived: bool) -> bool {
    chat_controls_offered && !archived
}

/// Only Ready offers the screen viewer: other phases have no live guest screen (would show an empty
/// frame) and are already reported by the adjacent VM control.
pub(crate) fn vm_screen_control_is_offered_for(vm_control_offered: bool, phase: &str) -> bool {
    vm_control_offered && phase == vm_lease::VmPhase::Ready.wire()
}

/// Labels name the single valid action for the phase rather than repeating state (e.g. "Take VM
/// away" conveys both current state and press effect).
pub(crate) fn vm_control_appearance(
    phase: &str,
) -> (&'static str, Color, Option<VmControlActionWire>) {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    match phase {
        "idle" | "waiting" | "booting" | "pausing" => (
            crate::localization::text("Take VM away"),
            header_vm_pending_color(),
            Some(VmControlActionWire::Release),
        ),
        "ready" | "degraded" => (
            crate::localization::text("Take VM away"),
            header_vm_ready_color(),
            Some(VmControlActionWire::Release),
        ),
        // Nothing to decide: the slot is not free until QEMU is gone, and
        // asking again before then could only be refused.
        "stopping" => (
            crate::localization::text("VM stopping"),
            header_vm_pending_color(),
            None,
        ),
        "failed" => (
            crate::localization::text("VM failed · retry"),
            header_vm_failed_color(),
            Some(VmControlActionWire::Grant),
        ),
        _ => (
            crate::localization::text("Grant VM"),
            header_vm_off_color(),
            Some(VmControlActionWire::Grant),
        ),
    }
}

/// Updates the button immediately in the press frame to prevent a snapshot-clock race where a
/// second click lands after the label flips to the opposite action.
pub(crate) fn vm_control_decided_appearance(
    phase: &str,
    action: VmControlActionWire,
) -> (&'static str, Color) {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let label = match (action, phase) {
        (VmControlActionWire::Grant, _) => crate::localization::text("Granting VM"),
        // Nothing is being taken away that the person ever had: the press
        // withdraws a request that has not produced a guest yet.
        (VmControlActionWire::Release, "waiting" | "booting") => {
            crate::localization::text("Cancelling VM")
        }
        (VmControlActionWire::Release, _) => crate::localization::text("Taking VM away"),
    };
    (label, header_vm_pending_color())
}

/// Extracts only (phase, failure) to detect host answers: unlike detail fields (e.g. ready-guest
/// app counts), these change only on an actual host decision.
pub(crate) fn vm_decision_answer(status: Option<&VmStatusWire>) -> (&str, Option<&str>) {
    status.map_or(("off", None), |status| {
        (status.phase.as_str(), status.failure.as_deref())
    })
}

/// Settles as soon as (phase, failure) differs from `pressed` (including failures) or once `waited`
/// exceeds the hold so a lost request cannot wedge the control.
pub(crate) fn vm_control_decision_is_settled(
    pressed: (&str, Option<&str>),
    current: (&str, Option<&str>),
    waited: Duration,
) -> bool {
    current != pressed || waited >= VM_CONTROL_DECISION_HOLD
}

pub(crate) trait VmPhaseWord {
    fn as_deref_phase(&self) -> &str;
}

impl VmPhaseWord for Option<VmStatusWire> {
    fn as_deref_phase(&self) -> &str {
        self.as_ref().map_or("off", |status| status.phase.as_str())
    }
}

/// Prepends transient VM status (revision, slot, or failure) before the workspace line so
/// narrow-window clipping drops the static branch/base (shown elsewhere) instead of the newest VM
/// info.
pub(crate) fn workspace_line_with_vm(vm: Option<&str>, workspace: &str) -> String {
    match vm {
        Some(status) => format!("{status}  ·  {workspace}"),
        None => workspace.to_owned(),
    }
}

pub(crate) fn vm_status_summary(status: &VmStatusWire) -> String {
    let mut summary = format!("VM {}", status.phase);
    if let Some(revision) = &status.revision_oid {
        summary.push_str(&format!(" · {}", short_oid(revision)));
        summary.push_str(if status.accepted {
            " · accepted"
        } else {
            " · diagnostic"
        });
    }
    if status
        .profile
        .as_deref()
        .is_some_and(|profile| profile != "normal")
    {
        summary.push_str(&format!(
            " · {} profile",
            status.profile.as_deref().unwrap_or_default()
        ));
    }
    if let Some(detail) = status.failure.as_ref().or(status.detail.as_ref()) {
        summary.push_str(" · ");
        summary.push_str(detail);
    }
    summary
}

/// Parses absolute `path:line` or relative/absolute `path#Lline` (resolved against `places`,
/// worktree then workspace); refuses malformed `:suffix` instead of reading it as part of the path.
pub(crate) fn parse_file_review_target(
    destination: &str,
    places: &[PathBuf],
) -> Result<FileReviewRequest> {
    if places.is_empty() || places.iter().any(|place| !place.is_absolute()) {
        bail!("source link worktree must be absolute");
    }
    let destination = match crate::markdown::strip_local_file_scheme(destination) {
        Some(path) => path,
        None if destination.contains("://") => {
            bail!("only local file:/// source links can be opened");
        }
        None => destination,
    };
    let (path, line, github_line) = if let Some((path, line)) = destination.rsplit_once("#L") {
        (path, Some(line), true)
    } else if let Some((path, line)) = destination.rsplit_once(':') {
        (path, Some(line), false)
    } else {
        (destination, None, false)
    };
    let path = Path::new(path);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        if line.is_some() && !github_line {
            bail!("only a path#Lline source link may name a line of a relative path");
        }
        if path.as_os_str().is_empty()
            || path.components().any(|component| {
                !matches!(
                    component,
                    std::path::Component::CurDir | std::path::Component::Normal(_)
                )
            })
        {
            bail!("relative source links must stay inside their chat worktree");
        }
        places
            .iter()
            .map(|place| place.join(path))
            .find(|candidate| candidate.is_file())
            .with_context(|| {
                let places = places
                    .iter()
                    .map(|place| place.display().to_string())
                    .collect::<Vec<_>>()
                    .join(" or ");
                format!("there is no file {} in {places}", path.display())
            })?
    };
    let line = line
        .map(|line| {
            if github_line {
                crate::markdown::parse_github_line_anchor(line)
                    .context("source link line must be a valid positive line or range")
            } else {
                let parsed = line
                    .parse::<usize>()
                    .context("source link line is not a number")?;
                if parsed == 0 {
                    bail!("source link line must be at least one");
                }
                Ok(parsed)
            }
        })
        .transpose()?;
    Ok(FileReviewRequest { path, line })
}

/// Spawns a Mutator helper process so file I/O stays off the UI thread; opens text snapshots
/// read-only in Notepad and reveals non-text/folders in File Explorer.
pub(crate) fn spawn_file_review(
    request: FileReviewRequest,
    activation_token: Option<&str>,
) -> Result<Child> {
    spawn_notepad_review(
        "source review",
        &NotepadReviewRequest::File(request),
        activation_token,
    )
}

pub(crate) fn spawn_diagnostic_review(
    request: DiagnosticReviewRequest,
    activation_token: Option<&str>,
) -> Result<Child> {
    validate_review_label(&request.label, "diagnostic")?;
    ensure!(
        request.content.len() <= crate::DIAGNOSTIC_RAW_MAX_BYTES,
        "diagnostic review exceeds its bounded text limit"
    );
    spawn_notepad_review(
        "frozen diagnostic review",
        &NotepadReviewRequest::Diagnostic(request),
        activation_token,
    )
}

pub(crate) fn spawn_message_review(
    request: MessageReviewRequest,
    activation_token: Option<&str>,
) -> Result<Child> {
    validate_review_label(&request.label, "message")?;
    spawn_notepad_review(
        "message review",
        &NotepadReviewRequest::Message(request),
        activation_token,
    )
}

pub(crate) fn spawn_diff_review(
    request: impl Into<NotepadReviewRequest>,
    activation_token: Option<&str>,
) -> Result<Child> {
    spawn_notepad_review("diff review", &request.into(), activation_token)
}

fn validate_review_label(label: &str, what: &str) -> Result<()> {
    ensure!(
        !label.is_empty() && label.chars().count() <= 240,
        "{what} review label must contain 1..=240 characters"
    );
    Ok(())
}

fn spawn_notepad_review(
    what: &str,
    request: &NotepadReviewRequest,
    activation_token: Option<&str>,
) -> Result<Child> {
    spawn_auxiliary_window(NOTEPAD_REVIEW_ARGUMENT, what, request, activation_token)
}

const CAPTURED_TEXT_SUBTITLE: &str = "Read only";

pub(crate) fn notepad_item(request: NotepadReviewRequest) -> Result<serde_json::Value> {
    Ok(match request {
        NotepadReviewRequest::Diff(diff) => serde_json::to_value(diff)?,
        NotepadReviewRequest::PagedDiff(diff) => serde_json::to_value(diff)?,
        NotepadReviewRequest::File(file) => {
            ensure!(
                file.path.is_absolute(),
                "source review path must be absolute"
            );
            let text = match read_file_link(&file.path)? {
                FileLinkContent::Text(text) => text,
                FileLinkContent::Other => {
                    bail!("{} is not text Notepad can show", file.path.display())
                }
            };
            file_review_item(&file, text)?
        }
        // A message is Markdown, and Notepad highlights a tab by its name.
        NotepadReviewRequest::Message(message) => serde_json::json!({
            "name": format!("{}.md", message.label),
            "subtitle": CAPTURED_TEXT_SUBTITLE,
            "text": message.content,
        }),
        NotepadReviewRequest::Diagnostic(diagnostic) => serde_json::json!({
            "name": diagnostic.label,
            "subtitle": CAPTURED_TEXT_SUBTITLE,
            "text": diagnostic.content,
        }),
    })
}

fn file_review_item(file: &FileReviewRequest, text: String) -> Result<serde_json::Value> {
    ensure!(
        file.path.is_absolute(),
        "source review path must be absolute"
    );
    ensure!(
        file.line != Some(0),
        "source review line must be at least one"
    );
    let name = file
        .path
        .file_name()
        .unwrap_or(file.path.as_os_str())
        .to_string_lossy()
        .into_owned();
    Ok(serde_json::json!({
        "name": name,
        "subtitle": file.path.display().to_string(),
        "text": text,
        "line": file.line,
    }))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FileLinkContent {
    Text(String),
    Other,
}

/// How much of a linked file is read before deciding it is not text, so a
/// link to a large video is told apart without reading all of it.
const FILE_LINK_TEXT_PROBE_BYTES: u64 = 64 * 1024;

/// Read what the link to `path` names. Opening it does not wait on a FIFO a
/// link could name in place of a file, and a FIFO or device is refused.
pub(crate) fn read_file_link(path: &Path) -> Result<FileLinkContent> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .with_context(|| format!("open source file {}", path.display()))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect source file {}", path.display()))?;
    if metadata.is_dir() {
        return Ok(FileLinkContent::Other);
    }
    ensure!(
        metadata.is_file(),
        "source review target {} is not a regular file",
        path.display()
    );
    let mut bytes = Vec::new();
    (&file)
        .take(FILE_LINK_TEXT_PROBE_BYTES)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read source file {}", path.display()))?;
    if !begins_like_text(&bytes) {
        return Ok(FileLinkContent::Other);
    }
    let rest = crate::read_content_bytes(&file)
        .with_context(|| format!("read source file {}", path.display()))?;
    bytes.extend_from_slice(&rest);
    Ok(String::from_utf8(bytes).map_or(FileLinkContent::Other, FileLinkContent::Text))
}

/// Whether `prefix`, the start of a file, can be the start of UTF-8 text: no
/// NUL byte, and nothing invalid but a character the probe cut in half.
fn begins_like_text(prefix: &[u8]) -> bool {
    !prefix.contains(&0)
        && std::str::from_utf8(prefix).map_or_else(|error| error.error_len().is_none(), |_| true)
}

const NOTEPAD_OWNER: &str = "Mutator";

/// Delivers directly to an open Notepad window when present (avoids desktop standing up a
/// placeholder frame for a short-lived launcher); `token` arrives as an arg because `main` strips
/// `XDG_ACTIVATION_TOKEN` before role dispatch.
pub(crate) fn open_notepad_review(token: Option<String>) -> Result<()> {
    use std::net::Shutdown;
    use std::os::fd::AsFd;
    let bytes = crate::read_content_bytes(std::io::stdin().lock())?;
    let request: NotepadReviewRequest =
        serde_json::from_slice(&bytes).context("read what Notepad is to show")?;
    let item = match request {
        NotepadReviewRequest::File(file) if file.path.is_absolute() => {
            match read_file_link(&file.path)? {
                FileLinkContent::Text(text) => file_review_item(&file, text)?,
                FileLinkContent::Other => {
                    return reveal_in_file_explorer(&file.path, token.as_deref());
                }
            }
        }
        request => notepad_item(request)?,
    };
    let runtime =
        std::env::var_os("XDG_RUNTIME_DIR").context("the session has no runtime directory")?;
    if deliver_to_open_notepad(Path::new(&runtime), &item, token.as_deref())? {
        return Ok(());
    }
    let bytes = serde_json::to_vec(&item)?;
    let (directory, listener) = notepad_review_listener(Path::new(&runtime))?;
    let socket = directory.path().join("item.sock");
    listener.set_nonblocking(true)?;
    let mut arguments = vec![
        format!("--owner={NOTEPAD_OWNER}"),
        format!("--diff-socket={}", socket.display()),
    ];
    if let Some(token) = token {
        arguments.push(format!("--activation-token={token}"));
    }
    let body = serde_json::to_vec(&serde_json::json!({
        "service": "application_launcher", "version": 1, "operation": "launch_command",
        "application": "notepad", "arguments": arguments,
    }))?;
    let uid = fs::metadata("/proc/self")?.uid();
    let answer = seeddesk_core::desktop_service::call(
        &seeddesk_core::desktop_service::socket_path(uid),
        &body,
        None,
        None,
        crate::host_pressure::dilated(Duration::from_secs(5)),
    )?;
    let answer: serde_json::Value = serde_json::from_slice(&answer)?;
    ensure!(
        answer["result"] == "launched" && answer["version"] == 1,
        "{}",
        answer["reason"]
            .as_str()
            .unwrap_or("The desktop could not open Notepad.")
    );
    let ready = seeddesk_wait::first_ready(
        &[(listener.as_fd(), seeddesk_wait::Interest::Readable)],
        &seeddesk_wait::Once::after(crate::host_pressure::dilated(Duration::from_secs(30))),
    )?;
    ensure!(
        ready.is_some(),
        "Notepad did not receive what it was to show."
    );
    let (mut stream, _) = listener.accept()?;
    stream.set_write_timeout(Some(crate::host_pressure::dilated(Duration::from_secs(30))))?;
    stream.write_all(&bytes)?;
    stream.shutdown(Shutdown::Write)?;
    Ok(())
}

/// Hand `item` to the Mutator's Notepad window when one is open, with the
/// token that brings it to the front. False when none is listening, or the
/// one that was closed before it took the item: Notepad has to be started.
fn deliver_to_open_notepad(
    runtime: &Path,
    item: &serde_json::Value,
    activation: Option<&str>,
) -> Result<bool> {
    use seeddesk_ui::notepad_owner::{self, Delivery, Request};
    let directory =
        notepad_owner::directory(&runtime.join(notepad_owner::RENDEZVOUS), NOTEPAD_OWNER);
    let Some(stream) =
        notepad_owner::connect(&directory).context("reach the open Notepad window")?
    else {
        return Ok(false);
    };
    let request = Request {
        owner: NOTEPAD_OWNER.to_owned(),
        path: None,
        comparison: Some(item),
        activation: activation.map(str::to_owned),
    };
    let delivery = notepad_owner::send(
        stream,
        &request,
        crate::host_pressure::dilated(Duration::from_secs(30)),
    )
    .context("hand the item to the open Notepad window")?;
    Ok(delivery == Delivery::Delivered)
}

pub(super) fn notepad_review_listener(
    runtime: &Path,
) -> Result<(tempfile::TempDir, std::os::unix::net::UnixListener)> {
    // Both applications receive their own runtime root. Only generation-
    // declared cooperation subtrees are mounted into both namespaces.
    let rendezvous = runtime.join(seeddesk_ui::notepad_owner::RENDEZVOUS);
    fs::create_dir_all(&rendezvous)?;
    let directory = tempfile::Builder::new()
        .prefix("notepad-review-")
        .tempdir_in(rendezvous)?;
    let listener = std::os::unix::net::UnixListener::bind(directory.path().join("item.sock"))?;
    Ok((directory, listener))
}

#[cfg(test)]
#[test]
fn a_notepad_comparison_crosses_private_launch_runtimes_without_a_disk_copy() {
    use std::io::Read;
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;
    let scratch = crate::tests_prelude::short_test_directory();
    let first = scratch.path().join("a");
    let second = scratch.path().join("b");
    let shared = scratch.path().join("shared");
    fs::create_dir_all(&shared).unwrap();
    for runtime in [&first, &second] {
        fs::create_dir_all(runtime.join("app")).unwrap();
        std::os::unix::fs::symlink(&shared, runtime.join("app/seeddesk-notepad")).unwrap();
    }
    let (directory, listener) = notepad_review_listener(&first).unwrap();
    let relative = directory.path().strip_prefix(&first).unwrap().to_owned();
    let mut client = UnixStream::connect(second.join(&relative).join("item.sock")).unwrap();
    let (mut server, _) = listener.accept().unwrap();
    let comparison =
        br#"{"path":"example.rs","against":"Against main","diff":"@@ -1 +1 @@\n-old\n+new\n"}"#;
    server.write_all(comparison).unwrap();
    server.shutdown(Shutdown::Write).unwrap();
    let mut received = Vec::new();
    client.read_to_end(&mut received).unwrap();
    assert_eq!(received, comparison);
    assert_eq!(
        fs::read_dir(directory.path()).unwrap().count(),
        1,
        "only the socket lives on disk"
    );
    drop(directory);
    assert!(!second.join(relative).exists());
}

#[cfg(test)]
#[test]
fn a_notepad_review_reaches_the_open_notepad_window_without_starting_notepad() {
    use seeddesk_ui::notepad_owner;
    use std::io::Read;
    let scratch = crate::tests_prelude::short_test_directory();
    let runtime = scratch.path();
    let item = serde_json::json!({"name": "a.rs", "subtitle": "Read only", "text": "x\n"});
    assert!(
        !deliver_to_open_notepad(runtime, &item, Some("token")).unwrap(),
        "with no window open, Notepad has to be started"
    );
    let directory = notepad_owner::directory(&runtime.join(notepad_owner::RENDEZVOUS), "Mutator");
    fs::create_dir_all(&directory).unwrap();
    let listener =
        std::os::unix::net::UnixListener::bind(directory.join(notepad_owner::SOCKET)).unwrap();
    for (answer, delivered) in [(Some(1), true), (None, false)] {
        let received = std::thread::scope(|scope| {
            let window = scope.spawn(|| {
                let (mut stream, _) = listener.accept().unwrap();
                let mut bytes = Vec::new();
                stream.read_to_end(&mut bytes).unwrap();
                if let Some(answer) = answer {
                    stream.write_all(&[answer]).unwrap();
                }
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
            });
            assert_eq!(
                deliver_to_open_notepad(runtime, &item, Some("token")).unwrap(),
                delivered
            );
            window.join().unwrap()
        });
        assert_eq!(
            received,
            serde_json::json!({
                "owner": "Mutator", "path": null, "comparison": item, "activation": "token",
            })
        );
    }
}

/// Spawns a strictly read-only VM viewer process from this Mutator artifact; passes a single
/// validated chat-host capability via stdin with no guest-input controls.
pub(crate) fn spawn_vm_screen_window(
    request: &VmScreenWindowRequest,
    activation_token: Option<&str>,
) -> Result<Child> {
    spawn_auxiliary_window(
        VM_SCREEN_WINDOW_ARGUMENT,
        "VM viewer",
        request,
        activation_token,
    )
}

#[cfg(test)]
thread_local! {
    /// Records auxiliary window requests in tests, where a no-op stand-in process runs instead of
    /// re-execing the test binary as a window.
    pub(crate) static STARTED_AUXILIARY_WINDOWS: std::cell::RefCell<Vec<(String, serde_json::Value)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Start this exact Mutator artifact as the separate window `role` names and
/// hand it `request` over stdin, one JSON line.
fn spawn_auxiliary_window(
    role: &str,
    what: &str,
    request: &impl serde::Serialize,
    activation_token: Option<&str>,
) -> Result<Child> {
    #[cfg(test)]
    {
        let _ = activation_token;
        let request =
            serde_json::to_value(request).with_context(|| format!("write {what} request"))?;
        STARTED_AUXILIARY_WINDOWS
            .with(|started| started.borrow_mut().push((role.to_owned(), request)));
        Command::new("/bin/true")
            .stdin(Stdio::null())
            .spawn()
            .with_context(|| format!("start {what} window stand-in"))
    }
    #[cfg(not(test))]
    {
        let mut command = auxiliary_window_command(role, activation_token)?;
        let mut child = command
            .spawn()
            .with_context(|| format!("start {what} window"))?;
        let written = (|| -> Result<()> {
            let mut input = child
                .stdin
                .take()
                .with_context(|| format!("{what} child did not open its request pipe"))?;
            serde_json::to_writer(&mut input, request)
                .with_context(|| format!("write {what} request"))?;
            input
                .write_all(b"\n")
                .with_context(|| format!("finish {what} request"))?;
            Ok(())
        })();
        if let Err(error) = written {
            terminate_process_tree(&mut child);
            return Err(error);
        }
        Ok(child)
    }
}

/// Forwards the press's activation token to the child process: SeedDesk maps separate-process
/// windows behind the active window (flashing taskbar) unless they redeem a forwarded token.
pub(super) fn auxiliary_window_command(
    role: &str,
    activation_token: Option<&str>,
) -> Result<Command> {
    let executable = std::env::current_exe().context("locate running Mutator executable")?;
    let mut command = Command::new(executable);
    command
        .arg(role)
        .env_remove(crate::XDG_ACTIVATION_TOKEN_ENVIRONMENT)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .process_group(0);
    if let Some(token) = activation_token.filter(|token| crate::valid_activation_token(token)) {
        command.env(crate::XDG_ACTIVATION_TOKEN_ENVIRONMENT, token);
    }
    Ok(command)
}

pub(crate) fn reap_auxiliary_children(children: &mut Vec<Child>) -> Vec<String> {
    let mut failures = Vec::new();
    children.retain_mut(|child| match try_wait_observed_child(child) {
        Ok(None) => true,
        Ok(Some(status)) => {
            if !status.success() {
                failures.push(format!("A review or viewer window failed ({status})."));
            }
            false
        }
        Err(error) => {
            let _ = diagnostic_line(format!(
                "mutator_auxiliary_window_reap_failed error={error}\n"
            ));
            failures.push(format!(
                "Could not check a review or viewer window: {error}"
            ));
            terminate_process_tree(child);
            false
        }
    });
    failures
}

pub(crate) fn admit_auxiliary_window(
    children: &mut Vec<Child>,
    spawn: impl FnOnce() -> Result<Child>,
) -> Result<()> {
    auxiliary_window_capacity(children, 0)?;
    // Reserve vector capacity before spawn() so no fallible allocation sits between creating the
    // child and storing its handle (prevents leaking an untracked process).
    children
        .try_reserve(1)
        .context("reserve auxiliary window process slot")?;
    children.push(spawn()?);
    Ok(())
}

/// Enforces MAX_AUXILIARY_WINDOWS across open and `waiting` windows; callers must reap and report
/// failed children before admission so errors aren't discarded.
fn auxiliary_window_capacity(children: &[Child], waiting: usize) -> Result<()> {
    ensure!(
        children.len().saturating_add(waiting) < MAX_AUXILIARY_WINDOWS,
        "{MAX_AUXILIARY_WINDOWS} separate review or VM windows are already open; close one before opening another"
    );
    Ok(())
}

pub(crate) type AuxiliaryWindowSpawn = Box<dyn FnOnce(Option<&str>) -> Result<Child>>;

pub(crate) type AuxiliaryWindowOpened = Box<dyn FnOnce(&mut Mutator, Result<()>)>;

pub(crate) struct PendingAuxiliaryWindow {
    request: u64,
    token: XdgActivationTokenV1,
    spawn: AuxiliaryWindowSpawn,
    opened: AuxiliaryWindowOpened,
}

pub(crate) type WebAddressFailed = Box<dyn FnOnce(&mut Mutator, anyhow::Error) + Send>;

pub(crate) struct PendingWebAddress {
    request: u64,
    token: XdgActivationTokenV1,
    address: String,
    failed: WebAddressFailed,
}

impl Mutator {
    /// Requests an XDG activation token citing the latest input press and defers `spawn` one round
    /// trip so SeedDesk maps the child window in front; if unavailable, spawns immediately behind.
    pub(crate) fn open_auxiliary_window(
        &mut self,
        spawn: impl FnOnce(Option<&str>) -> Result<Child> + 'static,
        opened: impl FnOnce(&mut Self, Result<()>) + 'static,
    ) {
        self.open_auxiliary_window_for(Some(MUTATOR_CLIENT_APP_ID), spawn, opened);
    }

    /// Like open_auxiliary_window, scoped to `app_id`; pass `None` when a helper decides target app
    /// after launch (e.g. Notepad vs File Explorer), since the desktop rejects tokens redeemed by a
    /// different app_id.
    pub(crate) fn open_auxiliary_window_for(
        &mut self,
        app_id: Option<&'static str>,
        spawn: impl FnOnce(Option<&str>) -> Result<Child> + 'static,
        opened: impl FnOnce(&mut Self, Result<()>) + 'static,
    ) {
        self.reap_auxiliary_windows();
        if let Err(error) = auxiliary_window_capacity(
            &self.auxiliary_children,
            self.pending_auxiliary_windows.len(),
        ) {
            opened(self, Err(error));
            return;
        }
        let Some((request, token)) = self.request_activation_token(app_id) else {
            let result = admit_auxiliary_window(&mut self.auxiliary_children, || spawn(None));
            opened(self, result);
            return;
        };
        self.pending_auxiliary_windows.push(PendingAuxiliaryWindow {
            request,
            token,
            spawn: Box::new(spawn),
            opened: Box::new(opened),
        });
    }

    /// Requests an unbound activation token (machine chooses browser) and delegates opening to the
    /// desktop (for keyring bus access; see `web_address_request`). Invalid URLs fail
    /// synchronously; desktop/launch errors go to `failed`.
    pub(crate) fn open_web_address(
        &mut self,
        address: &str,
        failed: impl FnOnce(&mut Self, anyhow::Error) + Send + 'static,
    ) -> Result<()> {
        web_address_request(address, None)?;
        let Some((request, token)) = self.request_activation_token(None) else {
            self.send_web_address(address, None, Box::new(failed));
            return Ok(());
        };
        self.pending_web_addresses.push(PendingWebAddress {
            request,
            token,
            address: address.to_owned(),
            failed: Box::new(failed),
        });
        Ok(())
    }

    /// Dispatches the desktop open-URL request off the UI thread; routes both immediate and async
    /// desktop refusals to `failed`.
    fn send_web_address(
        &mut self,
        address: &str,
        activation_token: Option<&str>,
        failed: WebAddressFailed,
    ) {
        let request = match web_address_request(address, activation_token) {
            Ok(request) => request,
            Err(error) => return failed(self, error),
        };
        if !web_address_kept_by_test(&request) {
            // The queue takes the answer's callback even when it refuses the
            // request, so the callback is shared to report that refusal too.
            let failed = Arc::new(Mutex::new(Some(failed)));
            let answered = Arc::clone(&failed);
            let take = |slot: &Mutex<Option<WebAddressFailed>>| {
                slot.lock().ok().and_then(|mut slot| slot.take())
            };
            let queued = self.filesystem(
                "open-web-address".to_owned(),
                crate::frontend::filesystem::ProgressLabel::navigation(
                    "progress.Opening your browser…",
                ),
                move || ask_desktop_to_open_web_address(&request),
                move |window, result| {
                    if let (Err(error), Some(failed)) = (result, take(&answered)) {
                        let _ = diagnostic_line(format!(
                            "mutator_web_address_open_failed error={error:#}\n"
                        ));
                        failed(window, error);
                    }
                },
            );
            if let (Err(error), Some(failed)) = (queued, take(&failed)) {
                return failed(self, error);
            }
        }
        // The record says that an address was opened, and whether the browser
        // was handed a token to come forward with, never which address it was.
        let _ = diagnostic_line(format!(
            "mutator_web_address_opened activation_token={}\n",
            activation_token.is_some()
        ));
    }

    /// Requests an XDG activation token citing this window's latest input press; `app_id` restricts
    /// which app may redeem it when known.
    fn request_activation_token(
        &mut self,
        app_id: Option<&str>,
    ) -> Option<(u64, XdgActivationTokenV1)> {
        if self.last_input_serial == 0 {
            return None;
        }
        let seat = self.last_input_seat.clone()?;
        let activation = self.activation.as_ref()?.bound_global().ok()?;
        let request = self.next_activation_request;
        self.next_activation_request = request.wrapping_add(1);
        let surface = self.window.wl_surface().clone();
        let serial = self.last_input_serial;
        let token = activation.get_activation_token(
            &self.queue_handle,
            ActivationRequestData {
                app_id: app_id.map(str::to_owned),
                seat_and_serial: Some((seat.clone(), serial)),
                surface: Some(surface.clone()),
                udata: request,
            },
        );
        if let Some(app_id) = app_id {
            token.set_app_id(app_id.to_owned());
        }
        token.set_serial(serial, &seat);
        token.set_surface(&surface);
        token.commit();
        Some((request, token))
    }

    /// Report why a separate window opened for the chat `identity` could not
    /// start. The chat is looked up again, since the answer arrives a round
    /// trip after the press; a chat that has gone since leaves the band.
    pub(crate) fn report_failure_for_chat(&mut self, identity: &str, text: String) {
        match self
            .chats
            .iter()
            .position(|entry| entry.identity() == identity)
        {
            Some(index) => self.report_chat_failure(index, text),
            None => self.notice = Some(Notice::raw(text)),
        }
        self.frames.invalidate();
    }

    pub(crate) fn start_pending_launch(&mut self, request: u64, token: String) {
        if let Some(index) = self
            .pending_web_addresses
            .iter()
            .position(|pending| pending.request == request)
        {
            let PendingWebAddress {
                token: proxy,
                address,
                failed,
                ..
            } = self.pending_web_addresses.remove(index);
            proxy.destroy();
            self.send_web_address(&address, Some(&token), failed);
            self.frames.invalidate();
            return;
        }
        let Some(index) = self
            .pending_auxiliary_windows
            .iter()
            .position(|pending| pending.request == request)
        else {
            return;
        };
        let PendingAuxiliaryWindow {
            token: proxy,
            spawn,
            opened,
            ..
        } = self.pending_auxiliary_windows.remove(index);
        proxy.destroy();
        self.reap_auxiliary_windows();
        let result = admit_auxiliary_window(&mut self.auxiliary_children, || spawn(Some(&token)));
        opened(self, result);
        self.frames.invalidate();
    }
}
