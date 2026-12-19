//! App calls: a Mutator chat's typed call to a window the person shared with
//! it through Take Over, or a sandboxed app's authorized desktop service
//! request, relayed to the window's widget inspector provider.
//!
//! The broker owns only the mechanism: the call is sent while the chat's
//! grant covers the window and is not paused or locked — while the person
//! operates the window themselves, only commands and presses wait — and
//! reaches a minimized or covered window too. The answer is bounded
//! and validated, and a picture arrives as a sealed memory file the control
//! connection reads off this loop. What a call means belongs to the
//! application's shell; how it is presented belongs to the Mutator.
//!
//! Files travel the other way, from the Mutator to the window, the same
//! way: as descriptors, never as paths or bytes. The Mutator hands over a
//! read-only view of exactly the file it opened where the chat may read; the
//! broker never opens a path and never reads one. The control connection's
//! thread checks every passed file ([`PassedFile::admit`]): a regular file,
//! opened for reading only, of the size the call names, on a read-only mount.
//! Those checks ask the file's own file system, which may be a network server
//! or a FUSE daemon, so they never run on this loop. The loop takes only
//! checked files and hands each to the window's provider before the call.

use super::*;
use crate::window_access::{
    AppCallAnswer, AppCallFile, WindowOperation, WindowSessionCommand, WindowSessionReply,
};
use seeddesk_ui::app_calls::{self, Reply, Request};
use std::os::fd::{AsFd, OwnedFd};

/// Must stay under the Mutator and control-connection reply budgets so timeouts report cleanly
/// instead of dropping the connection.
const APP_CALL_ANSWER: Duration = Duration::from_secs(20);

pub(super) struct PendingAppCall {
    session: String,
    provider: WidgetInspector,
    query: u32,
    request: Request,
    deadline: Instant,
    recipient: Recipient,
    assembling: String,
    overflowed: bool,
    picture: Option<SealedPicture>,
    picture_refused: bool,
}

enum Recipient {
    Chat {
        reply: Box<WindowSessionReply>,
        response: std::sync::mpsc::SyncSender<GenerationControlResponse>,
    },
    Desktop(crate::socket_end::EndOnDrop<OwnedFd>),
}

impl Recipient {
    fn finish(
        self,
        result: Option<Reply>,
        error: Option<String>,
        unknown: bool,
        picture: Option<SealedPicture>,
    ) {
        match self {
            Self::Desktop(socket) => {
                // A description can span several service packets. Preserve UTF-8
                // boundaries and reserve room for escaping the JSON text.
                let body = serde_json::json!({"version":1, "reply":result, "error":error, "effect_unknown":unknown}).to_string();
                let mut rest = body.as_str();
                if rest.len() <= MAX_DESKTOP_SERVICE_MESSAGE_BYTES {
                    let _ = desktop_service::answer_call(&socket, rest.as_bytes());
                } else {
                    while !rest.is_empty() {
                        let mut end = rest.len().min(30 * 1024);
                        while !rest.is_char_boundary(end) {
                            end -= 1;
                        }
                        let part = serde_json::json!({"part":&rest[..end],"last":end==rest.len()})
                            .to_string();
                        if desktop_service::answer_call(&socket, part.as_bytes()).is_err() {
                            return;
                        }
                        rest = &rest[end..];
                    }
                }
            }
            Self::Chat {
                mut reply,
                response,
            } => {
                reply.error = error;
                if unknown || result.is_some() {
                    reply.app_call = Some(AppCallAnswer {
                        reply: result.map(Box::new),
                        effect_unknown: unknown,
                    });
                }
                if let Some(picture) = picture {
                    let _ = response.try_send(GenerationControlResponse::WindowSessionPicture {
                        version: GENERATION_CONTROL_VERSION,
                        reply,
                        picture,
                    });
                } else {
                    send_app_call_reply(&response, *reply);
                }
            }
        }
    }
}

/// A sealed memfd holding exactly `size` bytes of one PNG. Its seals make
/// the content immutable and its reads non-blocking, so the control
/// connection's thread can read it without trusting the client further.
pub(crate) struct SealedPicture {
    file: std::fs::File,
    size: usize,
}

impl SealedPicture {
    fn admit(fd: OwnedFd, size: u32) -> Result<Self> {
        use rustix::fs::SealFlags;
        let size = size as usize;
        ensure!(
            (1..=app_calls::MAX_PICTURE_BYTES).contains(&size),
            "the picture is empty or too large"
        );
        let seals =
            rustix::fs::fcntl_get_seals(fd.as_fd()).context("the picture is not a memfd")?;
        ensure!(
            seals.contains(SealFlags::WRITE | SealFlags::SHRINK | SealFlags::GROW),
            "the picture is not sealed against change"
        );
        let file = std::fs::File::from(fd);
        let metadata = file.metadata().context("the picture cannot be inspected")?;
        ensure!(
            metadata.is_file() && metadata.len() == size as u64,
            "the picture's size is not the one declared"
        );
        Ok(Self { file, size })
    }

    /// Read and encode the picture into `reply`. Runs on the control
    /// connection's thread, never on the compositor loop.
    pub(crate) fn attach(self, mut reply: WindowSessionReply) -> WindowSessionReply {
        use std::os::unix::fs::FileExt;
        let declared = reply
            .app_call
            .as_ref()
            .and_then(|answer| answer.reply.as_ref())
            .and_then(|reply| reply.picture);
        let mut bytes = vec![0; self.size];
        let read = self
            .file
            .read_exact_at(&mut bytes, 0)
            .ok()
            .and_then(|()| app_calls::png_dimensions(&bytes))
            .filter(|&(width, height)| {
                declared.is_some_and(|picture| (picture.width, picture.height) == (width, height))
            });
        if read.is_some() {
            reply.image_png_base64 = Some(crate::window_access::image_base64(&bytes));
        } else {
            if let Some(answer) = reply
                .app_call
                .as_mut()
                .and_then(|answer| answer.reply.as_mut())
            {
                answer.picture = None;
            }
            reply.error = Some(
                "The application finished the call, but its picture is not a PNG of the size it declared."
                    .into(),
            );
        }
        reply
    }
}

/// A file an app call passes: the descriptor the Mutator sent, checked to be
/// a regular file opened for reading only, of the size named, on a read-only
/// mount. Only this type reaches the compositor loop.
pub(crate) struct PassedFile {
    name: String,
    size: u64,
    file: OwnedFd,
}

impl PassedFile {
    /// Must run off the compositor loop because fstat/fstatvfs may block on FUSE or network
    /// filesystems.
    pub(crate) fn admit(named: AppCallFile, file: OwnedFd) -> Result<Self> {
        use rustix::fs::{FileType, OFlags, StatVfsMountFlags};
        ensure!(
            app_calls::valid_file_name(&named.name),
            "a passed file's name is not a plain file name"
        );
        let flags = rustix::fs::fcntl_getfl(&file).context("the file cannot be inspected")?;
        ensure!(
            flags & OFlags::RWMODE == OFlags::RDONLY,
            "{} is not opened for reading only",
            named.name
        );
        let status = rustix::fs::fstat(&file).context("the file cannot be inspected")?;
        ensure!(
            FileType::from_raw_mode(status.st_mode) == FileType::RegularFile,
            "{} is not a regular file",
            named.name
        );
        ensure!(
            u64::try_from(status.st_size).ok() == Some(named.size),
            "{} is not the size the call names",
            named.name
        );
        // Last, so a directory or a wrongly sized file is refused for what
        // it is. The broker asks the mount itself rather than trusting the
        // sender to have made a read-only view.
        ensure!(
            rustix::fs::fstatvfs(&file)
                .is_ok_and(|mount| mount.f_flag.contains(StatVfsMountFlags::RDONLY)),
            "{} is not a read-only view",
            named.name
        );
        Ok(Self {
            name: named.name,
            size: named.size,
            file,
        })
    }
}

impl Runtime {
    /// Authorizes against the chat's grant and forwards pre-validated files (never statting them on
    /// the compositor loop) to the provider; answers once from the provider, expiry, or provider
    /// exit.
    pub(super) fn dispatch_app_call(
        &mut self,
        id: &str,
        window: u64,
        call: Request,
        (named, files): (Vec<AppCallFile>, Vec<PassedFile>),
        response: std::sync::mpsc::SyncSender<GenerationControlResponse>,
    ) {
        let request = WindowSessionCommand::Operate {
            request: WindowOperation::AppCall {
                window,
                call: call.clone(),
                files: named.clone(),
            },
        };
        let reply = match self.window_session_request(id, request) {
            Ok(reply) => reply,
            Err(error) => {
                service_window_access::send_window_session_response(&response, Err(error));
                return;
            }
        };
        let provider = match self.wayland.app_call_provider(window, &call) {
            Ok(provider) => provider,
            Err(error) => {
                send_app_call_reply(
                    &response,
                    WindowSessionReply {
                        error: Some(format!("{error:#}")),
                        ..reply
                    },
                );
                return;
            }
        };
        let files = (|| -> Result<Vec<PassedFile>> {
            ensure!(
                named.len() == files.len(),
                "the call names {} files and passed {}",
                named.len(),
                files.len()
            );
            ensure!(
                named.is_empty() || provider.version() >= app_calls::PROTOCOL_EDITION,
                "this window's application was built before windows could receive files; it can once it is started again from this SeedDesk"
            );
            Ok(files)
        })();
        let files = match files {
            Ok(files) => files,
            Err(error) => {
                warn!(event = "app_call_files_refused", session = %id, window, error = %format!("{error:#}"));
                send_app_call_reply(
                    &response,
                    WindowSessionReply {
                        error: Some(format!("The call was not sent: {error:#}.")),
                        ..reply
                    },
                );
                return;
            }
        };
        self.wayland.send_window_call(
            id,
            window,
            provider,
            call,
            files,
            Recipient::Chat {
                reply: Box::new(reply),
                response,
            },
        );
    }

    pub(super) fn invoke_window(&mut self, request: u64, window: u64, body: &[u8]) {
        let Some(index) = self
            .desktop_service_requests
            .iter()
            .position(|r| r.request == request)
        else {
            return;
        };
        let pending = &self.desktop_service_requests[index];
        let prepared = (|| -> Result<_> {
            ensure!(
                pending.subject.is_some()
                    && !desktop_service::connection_closed(&pending.connection)
                    && !pending.transport_retired,
                "The request has ended."
            );
            let sandbox = self
                .application_children
                .iter()
                .find(|c| c.instance == pending.application_instance)
                .and_then(|c| c.sandbox.as_ref())
                .context("The requesting app has closed.")?;
            let (call, named): (Request, Vec<AppCallFile>) = if pending.descriptor.is_some() {
                serde_json::from_slice(body)?
            } else {
                (serde_json::from_slice(body)?, Vec::new())
            };
            call.validate().map_err(anyhow::Error::msg)?;
            ensure!(
                if matches!(call, Request::Describe) {
                    sandbox.inspect_desktop
                } else {
                    sandbox.control_desktop
                },
                "The app does not have that desktop permission."
            );
            let id = format!("desktop:{:?}", pending.application_instance);
            ensure!(
                !self.wayland.app_call_pending(&id),
                "The previous request is still running."
            );
            let provider = self.wayland.app_call_provider(window, &call)?;
            let files = if let Some(socket) = &pending.descriptor {
                ensure!(
                    matches!(call, Request::Function { .. })
                        && (1..=app_calls::MAX_CALL_FILES).contains(&named.len())
                        && provider.version() >= app_calls::PROTOCOL_EDITION,
                    "This call cannot receive files."
                );
                // The authenticated portal has checked each file's type,
                // size, identity and read-only mount off the compositor
                // thread. Only it wrote to this new, prequeued socket.
                let views = seeddesk_core::read_only_view::receive(socket, named.len())?;
                named
                    .into_iter()
                    .zip(views)
                    .map(|(name, file)| PassedFile {
                        name: name.name,
                        size: name.size,
                        file: file.into(),
                    })
                    .collect()
            } else {
                Vec::new()
            };
            Ok((id, call, provider, files))
        })();
        match prepared {
            Ok((id, call, provider, files)) => {
                let socket = self.desktop_service_requests.remove(index).connection;
                self.wayland.send_window_call(
                    &id,
                    window,
                    provider,
                    call,
                    files,
                    Recipient::Desktop(socket),
                );
            }
            Err(error) => self.answer_desktop_service_request(
                request,
                serde_json::json!({"version":1,"result":"refused","reason":error.to_string()})
                    .to_string()
                    .into_bytes(),
            ),
        }
    }
}

impl WaylandState {
    fn send_window_call(
        &mut self,
        id: &str,
        window: u64,
        provider: WidgetInspector,
        call: Request,
        files: Vec<PassedFile>,
        recipient: Recipient,
    ) {
        let Ok(encoded) = serde_json::to_string(&call) else {
            return recipient.finish(
                None,
                Some("The call could not be encoded.".into()),
                false,
                None,
            );
        };
        let query = self.next_app_call_query;
        self.next_app_call_query = query.wrapping_add(1).max(1);
        for (index, file) in files.iter().enumerate() {
            provider.call_file(
                query,
                index as u32,
                file.file.as_fd(),
                (file.size >> 32) as u32,
                file.size as u32,
                file.name.clone(),
            );
        }
        // The provider's connection holds its own copies now.
        drop(files);
        let parts = crate::widget_inspection::widget_payload_parts(&encoded);
        let (last, earlier) = parts.split_last().expect("an encoded call has one part");
        for part in earlier {
            provider.call_chunk(query, (*part).to_owned());
        }
        provider.call(query, (*last).to_owned());
        info!(event = "app_call_sent", session = %id, window, query);
        self.pending_app_calls.push(PendingAppCall {
            session: id.to_owned(),
            provider,
            query,
            request: call,
            deadline: crate::clock::behaviour() + APP_CALL_ANSWER,
            recipient,
            assembling: String::new(),
            overflowed: false,
            picture: None,
            picture_refused: false,
        });
    }
}

impl WaylandState {
    /// Whether `session` already waits for a window's answer. A chat makes
    /// one call at a time; its Mutator serializes them as well.
    pub(super) fn app_call_pending(&self, session: &str) -> bool {
        self.pending_app_calls
            .iter()
            .any(|pending| pending.session == session)
    }

    /// Minimized, off-workspace, and background-tab live windows still answer app calls; only
    /// pointer presses require the window on screen.
    fn app_call_provider(&self, window: u64, call: &Request) -> Result<WidgetInspector> {
        let record = self
            .windows
            .iter()
            .find(|record| record.id == window && record.shell.alive())
            .context("The shared window has closed.")?;
        ensure!(
            record.mapped,
            "The shared window has not been placed on the desktop yet. Try again once it appears."
        );
        ensure!(
            !matches!(call, Request::Press { .. }) || record.presented(),
            "The window is hidden; a press needs the thing actually under its point."
        );
        let surface = record.surface().context("The shared window has closed.")?;
        self.widget_inspector_of(&surface)
            .filter(|provider| provider.version() >= app_calls::FIRST_EDITION)
            .cloned()
            .context(
                "This window does not offer app calls. Use window_control's pointer and keys instead.",
            )
    }

    pub(super) fn app_call_deadline(&self) -> Option<Instant> {
        self.pending_app_calls
            .iter()
            .map(|pending| pending.deadline + Duration::from_millis(1))
            .min()
    }

    pub(super) fn expire_app_calls(&mut self) {
        let now = crate::clock::behaviour();
        let (expired, waiting) = std::mem::take(&mut self.pending_app_calls)
            .into_iter()
            .partition::<Vec<_>, _>(|pending| pending.deadline <= now);
        self.pending_app_calls = waiting;
        for pending in expired {
            info!(event = "app_call_expired", session = %pending.session, query = pending.query);
            pending.unknown("The application did not answer in time.");
        }
    }

    pub(super) fn abandon_app_calls(&mut self, provider: &WidgetInspector) {
        let (abandoned, waiting) = std::mem::take(&mut self.pending_app_calls)
            .into_iter()
            .partition::<Vec<_>, _>(|pending| &pending.provider == provider);
        self.pending_app_calls = waiting;
        for pending in abandoned {
            pending.unknown("The window closed before it answered.");
        }
    }

    pub(super) fn accept_app_call_request(
        &mut self,
        provider: &WidgetInspector,
        request: seeddesk_widget_inspector_v1::Request,
    ) -> Option<seeddesk_widget_inspector_v1::Request> {
        use seeddesk_widget_inspector_v1::Request as Wire;
        let query = match &request {
            Wire::CallResultChunk { query, .. }
            | Wire::CallPicture { query, .. }
            | Wire::CallResult { query, .. }
            | Wire::CallUnavailable { query } => *query,
            _ => return Some(request),
        };
        let Some(index) = self
            .pending_app_calls
            .iter()
            .position(|pending| &pending.provider == provider && pending.query == query)
        else {
            warn!(
                event = "app_call_response_rejected",
                reason = "unexpected_query",
                query,
                "ignoring a stale app-call response and keeping the client connected"
            );
            return None;
        };
        match request {
            Wire::CallResultChunk { part, .. } => {
                let pending = &mut self.pending_app_calls[index];
                if !pending.overflowed {
                    if pending.assembling.len() + part.len() > app_calls::MAX_REPLY_BYTES {
                        pending.overflowed = true;
                        pending.assembling = String::new();
                    } else {
                        pending.assembling.push_str(&part);
                    }
                }
            }
            Wire::CallPicture { picture, size, .. } => {
                let pending = &mut self.pending_app_calls[index];
                if pending.picture.is_some() {
                    pending.picture_refused = true;
                } else {
                    match SealedPicture::admit(picture, size) {
                        Ok(picture) => pending.picture = Some(picture),
                        Err(error) => {
                            warn!(
                                event = "app_call_response_rejected",
                                reason = "picture",
                                %error,
                                "refusing an app-call picture and keeping the client connected"
                            );
                            pending.picture_refused = true;
                        }
                    }
                }
            }
            Wire::CallUnavailable { .. } => {
                let pending = self.pending_app_calls.remove(index);
                pending.recipient.finish(
                    None,
                    Some(
                        "The application could not answer this call now. It did not act on it."
                            .into(),
                    ),
                    false,
                    None,
                );
            }
            Wire::CallResult { payload, .. } => {
                let pending = self.pending_app_calls.remove(index);
                pending.answer(payload);
            }
            _ => unreachable!("matched above"),
        }
        None
    }
}

impl PendingAppCall {
    fn answer(mut self, payload: String) {
        let validated = (|| -> Result<Reply> {
            ensure!(!self.overflowed, "the reply is oversized");
            let payload = std::mem::take(&mut self.assembling) + &payload;
            ensure!(
                payload.len() <= app_calls::MAX_REPLY_BYTES,
                "the reply is oversized"
            );
            let reply =
                serde_json::from_str::<Reply>(&payload).context("the reply is not valid")?;
            reply
                .validate_for(&self.request)
                .map_err(anyhow::Error::msg)?;
            ensure!(!self.picture_refused, "the picture was refused");
            ensure!(
                reply.picture.is_some() == self.picture.is_some(),
                "the picture does not match the reply"
            );
            Ok(reply)
        })();
        let reply = match validated {
            Ok(reply) => reply,
            Err(error) => {
                warn!(
                    event = "app_call_response_rejected",
                    reason = "invalid",
                    error = %format!("{error:#}"),
                    "using an unknown outcome and keeping the client connected"
                );
                return self.unknown("The application's answer was not valid.");
            }
        };
        info!(
            event = "app_call_answered",
            session = %self.session,
            query = self.query,
            outcome = ?reply.outcome
        );
        self.recipient
            .finish(Some(reply), None, false, self.picture);
    }

    fn unknown(self, reason: &str) {
        self.recipient.finish(None,Some(format!(
            "{reason} The call reached it, so it may have acted. Look at the window before deciding what to do, and do not repeat the call automatically."
        )),true,None);
    }
}

fn send_app_call_reply(
    response: &std::sync::mpsc::SyncSender<GenerationControlResponse>,
    reply: WindowSessionReply,
) {
    service_window_access::send_window_session_response(response, Ok(reply));
}
