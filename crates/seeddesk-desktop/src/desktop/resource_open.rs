//! Resource opening policy. Public bus objects and blocking file/association
//! work live in the portal worker; only this generation selects and launches.
use super::*;
use seeddesk_core::protected_places::Standing;
use seeddesk_core::resource_choice::{
    self as wire, ChoiceCall, ChoiceOperation, ChoiceReply, Handler, PortalCall, PortalOperation,
    PortalReply, ProgramKind, Question, Resource,
};
use std::sync::mpsc;

const CLAIM_WAIT: u64 = 30 * MICROS_PER_SECOND;
const HANDOFF_WAIT: u64 = 30 * MICROS_PER_SECOND;
const CATALOG_LOADING: &str = "The application list is still loading. Try again shortly.";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
enum OwnFilesCheck {
    Walking {
        walk: u64,
    },
    Asked {
        id: u64,
        target: Vec<u8>,
        standing: Standing,
        sandbox_id: String,
        write: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    handle: String,
    application: String,
    instance: DesktopApplicationInstance,
    origin: DesktopServiceOrigin,
    prepare_request: Option<u64>,
    question: Question,
    ticket: String,
    window: Option<DesktopApplicationInstance>,
    completion: Option<ChoiceReply>,
    selected: Option<Handler>,
    persist: bool,
    reveal: bool,
    activation_token: Option<String>,
    handed_off: bool,
    /// A generation-owned selection whose transport is committed elsewhere.
    /// This is never accepted from the public resource-choice wire.
    #[serde(default)]
    external_selection: bool,
    #[serde(default)]
    published_resource: Option<Resource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    own_files_check: Option<OwnFilesCheck>,
    wait_micros: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ResourceOpenState {
    pending: Vec<Pending>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ExternalSelection {
    pub(super) handler: Handler,
    pub(super) persist: bool,
    pub(super) activation_token: Option<String>,
    pub(super) confirmed: bool,
}

fn answer<T: Serialize>(request: u64, reply: &T) -> DesktopAction {
    json_service_reply(request, reply)
}
fn unavailable(request: u64, reason: impl Into<String>) -> DesktopAction {
    answer(
        request,
        &PortalReply::Unavailable {
            reason: reason.into(),
        },
    )
}
fn choice_unavailable(request: u64, reason: impl Into<String>) -> DesktopAction {
    answer(
        request,
        &ChoiceReply::Unavailable {
            reason: reason.into(),
        },
    )
}
fn same_owner(
    p: &Pending,
    application: &str,
    instance: DesktopApplicationInstance,
    origin: &DesktopServiceOrigin,
) -> bool {
    p.application == application
        && p.instance == instance
        && p.origin.delegated.as_ref().map(|s| (s.pid, s.start_ticks))
            == origin.delegated.as_ref().map(|s| (s.pid, s.start_ticks))
}
use seeddesk_desktop_applications::resource_open::runs_code;
pub(crate) use seeddesk_desktop_applications::resource_open::valid_activation;
fn valid_instance(instance: DesktopApplicationInstance) -> bool {
    match instance {
        DesktopApplicationInstance::Launch { serial } => serial != 0,
        DesktopApplicationInstance::Process { pid, start_ticks } => pid != 0 && start_ticks != 0,
    }
}

impl ResourceOpenState {
    pub(super) fn active(&self) -> bool {
        !self.pending.is_empty()
    }
    pub(super) fn next_wake(&self) -> Option<u64> {
        self.pending
            .iter()
            .map(|pending| pending.wait_micros)
            .filter(|remaining| *remaining > 0)
            .min()
    }
    /// Only launches which authenticated this task's ticket are included.
    /// Integration compares before/after sets to close precisely retired task
    /// windows, while ordinary Explorer launches remain outside this set.
    pub(super) fn chooser_instances(&self) -> BTreeSet<DesktopApplicationInstance> {
        self.pending
            .iter()
            .filter_map(|pending| pending.window)
            .collect()
    }
    pub(super) fn contains_handle(
        &self,
        instance: DesktopApplicationInstance,
        handle: &str,
    ) -> bool {
        self.pending
            .iter()
            .any(|pending| pending.instance == instance && pending.handle == handle)
    }
    /// Caller and origin are taken verbatim from the credential-bearing relay.
    /// `reveal` uses FileManager policy supplied by the sibling leaf; it must
    /// return a launch action without answering this service request itself.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_portal(
        &mut self,
        state: &mut DesktopState,
        request: u64,
        application: String,
        instance: DesktopApplicationInstance,
        origin: DesktopServiceOrigin,
        body: &[u8],
        descriptor: bool,
        reveal: impl FnOnce(
            &mut DesktopState,
            u64,
            &str,
            DesktopApplicationInstance,
            &DesktopServiceOrigin,
            PathBuf,
            Option<&str>,
        ) -> Result<DesktopAction, String>,
    ) -> DesktopAction {
        self.handle_portal_with_handlers(
            state,
            request,
            application,
            instance,
            origin,
            body,
            descriptor,
            None,
            reveal,
        )
    }

    /// Internal selection-only entry: reuse the ordinary chooser and defaults
    /// after the feature owner has qualified its candidates. No public field
    /// opts into this path and no OpenURI operation may consume its choice.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare_external_selection(
        &mut self,
        state: &mut DesktopState,
        request: u64,
        application: String,
        instance: DesktopApplicationInstance,
        origin: DesktopServiceOrigin,
        handle: String,
        question: Question,
        activation_token: Option<String>,
    ) -> DesktopAction {
        if !question.valid()
            || question.writable
            || question.omitted != 0
            || question
                .handlers
                .iter()
                .filter(|handler| handler.default)
                .count()
                > 1
        {
            return unavailable(request, "The application choice could not be prepared.");
        }
        let call = PortalCall {
            service: wire::PORTAL_SERVICE.into(),
            version: wire::VERSION,
            handle,
            operation: PortalOperation::Prepare {
                resource: question.resource,
                mime_type: question.mime_type,
                default: None,
                ask: false,
                writable: false,
                reveal: false,
                activation_token,
                caller: None,
                runs_when_opened: false,
                remember_file: false,
            },
        };
        self.handle_portal_with_handlers(
            state,
            request,
            application,
            instance,
            origin,
            &serde_json::to_vec(&call).expect("bounded internal selection"),
            false,
            Some(question.handlers),
            |_, _, _, _, _, _, _| unreachable!("selection cannot reveal a file"),
        )
    }

    #[cfg(test)]
    pub(super) fn clear_external_selection_for_test(&mut self) {
        if let Some(last) = self.pending.last_mut() {
            last.external_selection = false;
        }
    }

    pub(super) fn external_selection(
        &self,
        application: &str,
        instance: DesktopApplicationInstance,
        origin: &DesktopServiceOrigin,
        handle: &str,
    ) -> Option<ExternalSelection> {
        let pending = self.external_pending(application, instance, origin, handle)?;
        Some(ExternalSelection {
            handler: pending.selected.clone()?,
            persist: pending.persist,
            activation_token: pending.activation_token.clone(),
            confirmed: pending.window.is_some(),
        })
    }

    pub(super) fn has_external_selection(
        &self,
        application: &str,
        instance: DesktopApplicationInstance,
        origin: &DesktopServiceOrigin,
        handle: &str,
    ) -> bool {
        self.external_pending(application, instance, origin, handle)
            .is_some()
    }

    fn external_pending(
        &self,
        application: &str,
        instance: DesktopApplicationInstance,
        origin: &DesktopServiceOrigin,
        handle: &str,
    ) -> Option<&Pending> {
        self.pending.iter().find(|p| {
            p.external_selection
                && p.handle == handle
                && p.application == application
                && p.instance == instance
                && p.origin == *origin
        })
    }

    /// Only the separate feature owner calls this after its exact transport
    /// receipt. This updates chooser presentation, not attachment custody or
    /// application readiness. Repeating it cannot dispatch an application.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn complete_external_selection(
        &mut self,
        application: &str,
        instance: DesktopApplicationInstance,
        origin: &DesktopServiceOrigin,
        handle: &str,
        confirmed: bool,
        saved: bool,
        warning: Option<String>,
    ) -> bool {
        let Some(index) = self.pending.iter().position(|p| {
            p.external_selection
                && p.handle == handle
                && p.application == application
                && p.instance == instance
                && p.origin == *origin
        }) else {
            return false;
        };
        let p = &mut self.pending[index];
        if p.completion.is_some()
            || p.selected.is_none()
            || saved && (!confirmed || !p.persist)
            || warning.as_ref().is_some_and(|text| text.len() > 2048)
        {
            return false;
        }
        if p.window.is_none() {
            self.pending.remove(index);
            return true;
        }
        p.completion = Some(if confirmed {
            p.handed_off = true;
            p.published_resource = Some(p.question.resource.clone());
            ChoiceReply::Completed {
                application: p.selected.as_ref().unwrap().name.clone(),
                saved,
                warning,
            }
        } else {
            let Some(reason) = warning else {
                return false;
            };
            ChoiceReply::Unavailable { reason }
        });
        p.wait_micros = HANDOFF_WAIT;
        true
    }

    /// Refresh only an existing feature-owned result. The selected handler,
    /// action, credentials and original expiry remain exactly as issued.
    pub(super) fn refresh_external_warning(
        &mut self,
        application: &str,
        instance: DesktopApplicationInstance,
        origin: &DesktopServiceOrigin,
        handle: &str,
        warning: String,
    ) {
        if warning.len() > 2048 {
            return;
        }
        let Some(pending) = self.pending.iter_mut().find(|p| {
            p.external_selection
                && p.application == application
                && p.instance == instance
                && p.origin == *origin
                && p.handle == handle
        }) else {
            return;
        };
        match &mut pending.completion {
            Some(ChoiceReply::Completed { warning: held, .. }) if held.is_some() => {
                *held = Some(warning);
            }
            Some(ChoiceReply::Unavailable { reason }) => *reason = warning,
            _ => {}
        }
    }

    pub(super) fn cancel_external_selection(
        &mut self,
        application: &str,
        instance: DesktopApplicationInstance,
        origin: &DesktopServiceOrigin,
        handle: &str,
    ) -> DesktopAction {
        self.remove_where(|p| {
            p.external_selection
                && p.handle == handle
                && p.application == application
                && p.instance == instance
                && p.origin == *origin
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_portal_with_handlers(
        &mut self,
        state: &mut DesktopState,
        request: u64,
        application: String,
        instance: DesktopApplicationInstance,
        origin: DesktopServiceOrigin,
        body: &[u8],
        descriptor: bool,
        external_handlers: Option<Vec<Handler>>,
        reveal: impl FnOnce(
            &mut DesktopState,
            u64,
            &str,
            DesktopApplicationInstance,
            &DesktopServiceOrigin,
            PathBuf,
            Option<&str>,
        ) -> Result<DesktopAction, String>,
    ) -> DesktopAction {
        let external_selection = external_handlers.is_some();
        let Ok(call) = serde_json::from_slice::<PortalCall>(body) else {
            return unavailable(request, "The resource request was invalid.");
        };
        if descriptor
            || call.service != wire::PORTAL_SERVICE
            || call.version != wire::VERSION
            || origin
                .delegated
                .as_ref()
                .is_none_or(|s| s.pid == 0 || s.start_ticks == 0)
            || !origin.is_bounded()
            || !valid_instance(instance)
            || application.is_empty()
            || application.len() > 256
            || application.chars().any(char::is_control)
        {
            return unavailable(
                request,
                "The application behind this request could not be verified.",
            );
        }
        if let PortalOperation::SchemeSupported { scheme, default } = &call.operation {
            if !wire::valid_scheme(scheme) || default.as_deref().is_some_and(|s| !wire::valid_id(s))
            {
                return unavailable(request, "The URI scheme is invalid.");
            }
            let handlers = candidates(
                &format!("x-scheme-handler/{}", scheme.to_ascii_lowercase()),
                default.as_deref(),
            );
            return match scheme_supported(scheme, handlers.as_deref()) {
                Ok(supported) => answer(request, &PortalReply::Supported { supported }),
                Err(reason) => unavailable(request, reason),
            };
        }
        if !valid_portal_handle(&call.handle, "request") {
            return unavailable(request, "The resource request handle was invalid.");
        }
        if !external_selection
            && self
                .pending
                .iter()
                .any(|p| p.external_selection && p.instance == instance && p.handle == call.handle)
        {
            return unavailable(
                request,
                "That application choice has a separate handoff owner.",
            );
        }
        let receipt_only = matches!(&call.operation, PortalOperation::HandoffReceipt { .. });
        match call.operation {
            PortalOperation::Prepare {
                resource,
                mime_type,
                default,
                ask,
                writable,
                reveal: show,
                activation_token,
                caller,
                runs_when_opened,
                remember_file,
            } => {
                if generation_state(state).locked() {
                    return unavailable(
                        request,
                        "Unlock the desktop before opening this resource.",
                    );
                }
                if !resource.valid()
                    || !open_with::valid_mime_type(&mime_type)
                    || !valid_activation(activation_token.as_deref())
                    || default.as_deref().is_some_and(|s| !wire::valid_id(s))
                    || show && !matches!(resource, Resource::File { .. })
                    || matches!(&resource,Resource::Uri{uri} if wire::uri_scheme(uri).is_none_or(|scheme|mime_type!=format!("x-scheme-handler/{}",scheme.to_ascii_lowercase())))
                    || matches!(&resource,Resource::File{directory:true,..} if mime_type!="inode/directory")
                    || (runs_when_opened || remember_file)
                        && (show
                            || external_selection
                            || !matches!(
                                resource,
                                Resource::File {
                                    directory: false,
                                    ..
                                }
                            ))
                    || remember_file && (!runs_when_opened || caller.is_some())
                    || caller.as_deref().is_some_and(|caller| {
                        !wire::valid_id(caller)
                            || external_selection
                            || show
                            || !matches!(
                                resource,
                                Resource::File {
                                    directory: false,
                                    ..
                                }
                            )
                    })
                {
                    return unavailable(request, "The resource request was invalid.");
                }
                // Confined callers auto-open their own files only via the per-app+type Always
                // (`default`).
                // Types that run code or whose usual program executes them always prompt without
                // Always so future files never auto-run; via the session opener, only that single
                // file's pick is remembered.
                let remember = match caller {
                    None if remember_file => wire::Remember::ThisFile,
                    None if runs_when_opened => wire::Remember::Never,
                    None => wire::Remember::Default,
                    Some(_) if runs_when_opened || runs_code(&mime_type) => wire::Remember::Never,
                    Some(application) => wire::Remember::Caller { application },
                };
                let ask = ask || !remember.offers_always();
                if self.pending.len() >= wire::MAX_PENDING
                    || !external_selection
                        && portal_request_handle_in_use(
                            &generation_state(state),
                            instance,
                            &call.handle,
                        )
                    || self
                        .pending
                        .iter()
                        .any(|p| p.handle == call.handle && p.instance == instance)
                {
                    return unavailable(request, "Too many resource requests are waiting.");
                }
                let handlers = if let Some(handlers) = external_handlers {
                    handlers
                } else if show {
                    vec![Handler {
                        kind: ProgramKind::App,
                        program: FILE_EXPLORER_APPLICATION_ID.to_owned(),
                        name: "File Explorer".into(),
                        detail: String::new(),
                        claims: true,
                        default: true,
                        sandbox: None,
                    }]
                } else {
                    let Some(handlers) = candidates(&mime_type, default.as_deref()) else {
                        return unavailable(request, CATALOG_LOADING);
                    };
                    handlers
                };
                let selected = (!ask || show)
                    .then(|| handlers.iter().find(|h| h.default).cloned())
                    .flatten();
                // A ready but empty list is still a resource-choice task. It
                // retains the exact resource and permits cancellation while
                // explaining that no installed handler can be selected.
                let mut question = Question {
                    resource,
                    mime_type,
                    handlers,
                    writable,
                    omitted: 0,
                    remember,
                };
                if question.handlers.len() > wire::MAX_HANDLERS {
                    question.omitted = question.handlers.len() - wire::MAX_HANDLERS;
                    question.handlers.truncate(wire::MAX_HANDLERS);
                }
                while serde_json::to_vec(&ChoiceReply::Asked {
                    question: question.clone(),
                })
                .is_ok_and(|bytes| {
                    bytes.len()
                        > seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES - 1024
                }) {
                    if question.handlers.pop().is_none() {
                        return unavailable(request, "The application choice is too large.");
                    }
                    question.omitted += 1;
                }
                if !question.valid() {
                    return unavailable(request, "The application list could not be prepared.");
                }
                let mut p = Pending {
                    handle: call.handle,
                    application,
                    instance,
                    origin,
                    prepare_request: Some(request),
                    question,
                    ticket: format!("{}{}", wire::TICKET_PREFIX, uuid::Uuid::new_v4().simple()),
                    window: None,
                    completion: None,
                    selected: selected.clone(),
                    persist: false,
                    reveal: show,
                    activation_token,
                    handed_off: false,
                    external_selection,
                    published_resource: None,
                    own_files_check: None,
                    wait_micros: if external_selection && selected.is_some() {
                        0
                    } else {
                        CLAIM_WAIT
                    },
                };
                let action = if let Some(handler) = selected {
                    match begin_own_files_check_or_select(&mut p, request, handler, false) {
                        OwnFilesCheckStart::Continue(action) => action,
                        OwnFilesCheckStart::Cancelled(cancelled) => return cancelled,
                    }
                } else {
                    match launch_chooser(state, &p, request) {
                        Ok(action) => action,
                        Err(reason) => return unavailable(request, reason),
                    }
                };
                self.pending.push(p);
                action
            }
            PortalOperation::Cancel => {
                let Some(i) = self.pending.iter().position(|p| {
                    p.handle == call.handle && same_owner(p, &application, instance, &origin)
                }) else {
                    return answer(request, &PortalReply::Accepted);
                };
                let p = self.pending.remove(i);
                desktop_actions(
                    cancel_pending(p)
                        .into_iter()
                        .chain([answer(request, &PortalReply::Accepted)]),
                )
            }
            PortalOperation::Handoff { resource }
            | PortalOperation::HandoffReceipt { resource } => {
                let Some(p) = self.pending.iter_mut().find(|p| {
                    p.handle == call.handle && same_owner(p, &application, instance, &origin)
                }) else {
                    return unavailable(request, "That resource request is no longer waiting.");
                };
                let Some(handler) = p.selected.as_ref() else {
                    return unavailable(request, "Choose an application first.");
                };
                if p.own_files_check.is_some() {
                    return unavailable(
                        request,
                        "Waiting for permission to access SeedDesk's own files.",
                    );
                }
                if p.handed_off {
                    return if p.published_resource.as_ref() == Some(&resource) {
                        answer(
                            request,
                            &PortalReply::HandedOff {
                                application: handler.name.clone(),
                            },
                        )
                    } else {
                        unavailable(request, "The resource differs from the confirmed handoff.")
                    };
                }
                if receipt_only {
                    return unavailable(request, "There is no confirmed handoff receipt yet.");
                }
                if generation_state(state).locked() {
                    return unavailable(
                        request,
                        "That resource request can no longer be handed off.",
                    );
                }
                let published_resource = resource.clone();
                // The worker may replace one file with its document-store URI
                // only for the precise selected supported sandbox. URI requests
                // and native files must stay byte-for-byte identical.
                let resource = match handoff_resource(&p.question.resource, handler, resource) {
                    Ok(resource) => resource,
                    Err(reason) => return unavailable(request, reason),
                };
                let launch = if p.reveal {
                    let Resource::File { path, .. } = &p.question.resource else {
                        return unavailable(request, "A local file is required.");
                    };
                    reveal(
                        state,
                        request,
                        &p.application,
                        p.instance,
                        &p.origin,
                        PathBuf::from(std::ffi::OsString::from_vec(path.clone())),
                        p.activation_token.as_deref(),
                    )
                } else {
                    launch_resource(
                        state,
                        request,
                        handler,
                        &resource,
                        p.activation_token.as_deref(),
                        p.window.is_some(),
                    )
                };
                match launch {
                    Ok(DesktopAction::None) => unavailable(
                        request,
                        "The desktop did not hand the resource to an application.",
                    ),
                    Ok(action) => {
                        p.handed_off = true;
                        p.published_resource = Some(published_resource);
                        p.wait_micros = HANDOFF_WAIT;
                        desktop_actions([
                            action,
                            answer(
                                request,
                                &PortalReply::HandedOff {
                                    application: handler.name.clone(),
                                },
                            ),
                        ])
                    }
                    Err(reason) => unavailable(request, reason),
                }
            }
            PortalOperation::Complete { saved, warning } => {
                let Some(i) = self.pending.iter().position(|p| {
                    p.handle == call.handle && same_owner(p, &application, instance, &origin)
                }) else {
                    return unavailable(request, "That resource request has ended.");
                };
                if !self.pending[i].handed_off
                    || saved && !self.pending[i].persist
                    || warning.as_ref().is_some_and(|s| s.len() > 2048)
                {
                    return unavailable(request, "The resource completion was invalid.");
                }
                let p = &mut self.pending[i];
                if p.window.is_some() {
                    p.completion = Some(ChoiceReply::Completed {
                        application: p.selected.as_ref().unwrap().name.clone(),
                        saved,
                        warning,
                    });
                    p.wait_micros = HANDOFF_WAIT;
                } else {
                    self.pending.remove(i);
                }
                answer(request, &PortalReply::Accepted)
            }
            PortalOperation::Fail { reason } => {
                if reason.len() > 2048 {
                    return unavailable(request, "The failure detail was too long.");
                }
                let Some(i) = self.pending.iter().position(|p| {
                    p.handle == call.handle && same_owner(p, &application, instance, &origin)
                }) else {
                    return answer(request, &PortalReply::Accepted);
                };
                let p = &mut self.pending[i];
                let waiting = p.prepare_request.take();
                if p.window.is_some() {
                    p.completion = Some(ChoiceReply::Unavailable { reason });
                    p.wait_micros = HANDOFF_WAIT;
                } else {
                    self.pending.remove(i);
                }
                desktop_actions(
                    waiting
                        .map(|waiting| answer(waiting, &PortalReply::Cancelled))
                        .into_iter()
                        .chain([answer(request, &PortalReply::Accepted)]),
                )
            }
            PortalOperation::SchemeSupported { .. } => unreachable!(),
        }
    }

    pub(super) fn handle_choice(
        &mut self,
        request: u64,
        application: &str,
        instance: DesktopApplicationInstance,
        body: &[u8],
        descriptor: bool,
    ) -> DesktopAction {
        let Ok(call) = serde_json::from_slice::<ChoiceCall>(body) else {
            return choice_unavailable(request, "The application choice was invalid.");
        };
        if descriptor
            || application != FILE_EXPLORER_APPLICATION_ID
            || call.service != wire::CHOICE_SERVICE
            || call.version != wire::VERSION
            || !wire::valid_ticket(&call.ticket)
            || !valid_instance(instance)
        {
            return choice_unavailable(
                request,
                "This window cannot answer that application choice.",
            );
        }
        let Some(i) = self.pending.iter().position(|p| p.ticket == call.ticket) else {
            return choice_unavailable(request, "That application choice is no longer waiting.");
        };
        let p = &mut self.pending[i];
        if p.window.is_some_and(|window| window != instance)
            || !matches!(call.operation, ChoiceOperation::Claim) && p.window != Some(instance)
        {
            return choice_unavailable(
                request,
                "That application choice belongs to another window.",
            );
        }
        match call.operation {
            ChoiceOperation::Claim | ChoiceOperation::Status => {
                if let Some(completion) = p.completion.as_ref() {
                    return answer(request, completion);
                }
                if p.selected.is_some() {
                    return answer(request, &ChoiceReply::HandingOff);
                }
                p.window = Some(instance);
                p.wait_micros = 0;
                answer(
                    request,
                    &ChoiceReply::Asked {
                        question: p.question.clone(),
                    },
                )
            }
            ChoiceOperation::Select {
                kind,
                program,
                persist,
                activation_token,
            } => {
                if !valid_activation(activation_token.as_deref()) {
                    return choice_unavailable(request, "The confirmation token is invalid.");
                }
                if p.selected.is_some() {
                    return answer(request, &ChoiceReply::HandingOff);
                }
                let Some(handler) = p
                    .question
                    .handlers
                    .iter()
                    .find(|h| h.kind == kind && h.program == program)
                    .cloned()
                else {
                    return choice_unavailable(
                        request,
                        "Choose one of the applications in this list.",
                    );
                };
                let Some(waiter) = p.prepare_request.take() else {
                    return choice_unavailable(
                        request,
                        "The application that asked has stopped waiting.",
                    );
                };
                let persist = persist && p.question.remember.offers_always();
                p.activation_token = activation_token;
                let select_action =
                    match begin_own_files_check_or_select(p, waiter, handler, persist) {
                        OwnFilesCheckStart::Continue(action) => action,
                        OwnFilesCheckStart::Cancelled(cancelled) => {
                            self.pending.remove(i);
                            return desktop_actions([
                                cancelled,
                                answer(request, &ChoiceReply::Cancelled),
                            ]);
                        }
                    };
                desktop_actions([select_action, answer(request, &ChoiceReply::HandingOff)])
            }
            ChoiceOperation::Cancel => {
                let p = self.pending.remove(i);
                desktop_actions(
                    cancel_pending(p)
                        .into_iter()
                        .chain([answer(request, &ChoiceReply::Cancelled)]),
                )
            }
            ChoiceOperation::Acknowledge => {
                if p.completion.is_none() {
                    return choice_unavailable(
                        request,
                        "This resource has not finished being handed off.",
                    );
                }
                self.pending.remove(i);
                answer(request, &ChoiceReply::Cancelled)
            }
        }
    }

    pub(super) fn request_closed(&mut self, request: u64) -> DesktopAction {
        self.remove_where(|p| p.prepare_request == Some(request))
    }
    pub(super) fn application_exited(
        &mut self,
        application: &str,
        instance: DesktopApplicationInstance,
    ) -> DesktopAction {
        self.remove_where(|p| {
            (p.application == application && p.instance == instance)
                || (application == FILE_EXPLORER_APPLICATION_ID && p.window == Some(instance))
        })
    }
    pub(super) fn advance(&mut self, locked: bool, elapsed: u64) -> DesktopAction {
        let expired = self
            .pending
            .iter_mut()
            .filter_map(|p| {
                if p.wait_micros == 0 {
                    return None;
                }
                let expired = elapsed >= p.wait_micros;
                p.wait_micros = p.wait_micros.saturating_sub(elapsed);
                expired.then(|| (p.instance, p.handle.clone()))
            })
            .collect::<BTreeSet<_>>();
        self.remove_where(|p| locked || expired.contains(&(p.instance, p.handle.clone())))
    }
    fn remove_where(&mut self, mut remove: impl FnMut(&Pending) -> bool) -> DesktopAction {
        let mut actions = Vec::new();
        let mut i = 0;
        while i < self.pending.len() {
            if remove(&self.pending[i]) {
                actions.extend(cancel_pending(self.pending.remove(i)));
            } else {
                i += 1;
            }
        }
        desktop_actions(actions)
    }
    pub(super) fn validate(&self) -> Result<()> {
        if self.pending.len() > wire::MAX_PENDING {
            bail!("too many pending resource requests");
        }
        let mut handles = BTreeSet::new();
        let mut tickets = BTreeSet::new();
        for p in &self.pending {
            if !p.question.valid()
                || !wire::valid_ticket(&p.ticket)
                || !valid_portal_handle(&p.handle, "request")
                || !p.origin.is_bounded()
                || p.origin
                    .delegated
                    .as_ref()
                    .is_none_or(|s| s.pid == 0 || s.start_ticks == 0)
                || !valid_instance(p.instance)
                || p.window.is_some_and(|instance| !valid_instance(instance))
                || p.prepare_request == Some(0)
                || p.application.is_empty()
                || p.application.len() > 256
                || p.application.chars().any(char::is_control)
                || !valid_activation(p.activation_token.as_deref())
                || p.wait_micros > CLAIM_WAIT
                || !handles.insert((p.instance, p.handle.as_str()))
                || !tickets.insert(p.ticket.as_str())
                || p.selected
                    .as_ref()
                    .is_some_and(|h| !p.question.handlers.contains(h))
                || p.handed_off && p.selected.is_none()
                || p.handed_off != p.published_resource.is_some()
                || p.published_resource.as_ref().is_some_and(|resource| {
                    p.selected.as_ref().is_none_or(|handler| {
                        handoff_resource(&p.question.resource, handler, resource.clone()).is_err()
                    })
                })
                || p.persist && p.window.is_none()
                || p.persist && !p.question.remember.offers_always()
                || p.external_selection && (p.reveal || p.question.writable)
                || p.completion.is_some() && p.window.is_none()
                || p.prepare_request.is_some()
                    && ((p.selected.is_some() && p.own_files_check.is_none())
                        || p.handed_off
                        || p.completion.is_some())
                || p.own_files_check.as_ref().is_some_and(|check| {
                    p.prepare_request.is_none()
                        || p.selected
                            .as_ref()
                            .and_then(|h| h.sandbox.as_deref())
                            .is_none()
                        || p.handed_off
                        || p.completion.is_some()
                        || !matches!(p.question.resource, Resource::File { .. })
                        || match check {
                            OwnFilesCheck::Walking { walk } => *walk == 0,
                            OwnFilesCheck::Asked {
                                id,
                                target,
                                standing,
                                sandbox_id,
                                ..
                            } => {
                                *id == 0
                                    || standing.is_free()
                                    || !seeddesk_core::app_sandbox_launch::valid_application_id(
                                        sandbox_id,
                                    )
                                    || !seeddesk_core::desktop_protocol::valid_kept_open_path_bytes(
                                        target,
                                    )
                            }
                        }
                })
                || matches!(p.completion, Some(ChoiceReply::Completed { .. })) && !p.handed_off
                || p.completion.as_ref().is_some_and(|reply| {
                    !matches!(
                        reply,
                        ChoiceReply::Completed { .. } | ChoiceReply::Unavailable { .. }
                    )
                })
            {
                bail!("invalid resource-opening state");
            }
        }
        Ok(())
    }
}

fn cancel_pending(p: Pending) -> Vec<DesktopAction> {
    let mut actions = Vec::new();
    if let Some(request) = p.prepare_request {
        actions.push(answer(request, &PortalReply::Cancelled));
    }
    actions
}

// ---------------------------------------------- Flatpak own-files check & card

type OpenWalkOutcome = Result<(Vec<u8>, Standing), ()>;

struct RunningOpenWalk {
    walk: u64,
    results: mpsc::Receiver<OpenWalkOutcome>,
}

thread_local! {
    static OPEN_WALKS: RefCell<Vec<RunningOpenWalk>> = const { RefCell::new(Vec::new()) };
}

fn new_open_walk_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[cfg(not(test))]
fn walk_open_target(path: Vec<u8>) -> OpenWalkOutcome {
    let walk = seeddesk_core::link_free::walk_links(Path::new(OsStr::from_bytes(&path)))
        .map_err(|_| ())?;
    let places = protected_places();
    let (standing, error) = places.standing(&walk);
    if let Some(error) = error {
        eprintln!(
            "desktop: could not read one location record while checking {}: {error:#}",
            walk.walked.display()
        );
    }
    Ok((walk.walked.into_os_string().into_vec(), standing))
}

fn start_open_walk_as(walk: u64, path: Vec<u8>) -> bool {
    let (sender, results) = mpsc::sync_channel(1);
    #[cfg(test)]
    {
        let started = TEST_OPEN_WALKS.with(|walks| {
            let mut walks = walks.borrow_mut();
            if walks.refuse_starts {
                return false;
            }
            walks.started.push(TestOpenWalk {
                walk,
                path,
                sender: Some(sender),
            });
            true
        });
        if !started {
            return false;
        }
    }
    #[cfg(not(test))]
    {
        let spawned = std::thread::Builder::new()
            .name("open-own-files-walk".into())
            .spawn(move || {
                if sender.send(walk_open_target(path)).is_ok() {
                    super::transfer_mediation::notify_transfer_turn(
                        &std::sync::atomic::AtomicBool::new(false),
                    );
                }
            });
        if spawned.is_err() {
            return false;
        }
    }
    OPEN_WALKS.with(|walks| walks.borrow_mut().push(RunningOpenWalk { walk, results }));
    true
}

fn start_open_walk(path: Vec<u8>) -> Option<u64> {
    let walk = new_open_walk_id();
    start_open_walk_as(walk, path).then_some(walk)
}

enum OwnFilesCheckStart {
    Continue(DesktopAction),
    Cancelled(DesktopAction),
}

fn begin_own_files_check_or_select(
    p: &mut Pending,
    waiter: u64,
    handler: Handler,
    persist: bool,
) -> OwnFilesCheckStart {
    if handler.sandbox.is_some() {
        if let Resource::File { path, .. } = &p.question.resource {
            let Some(walk) = start_open_walk(path.clone()) else {
                return OwnFilesCheckStart::Cancelled(answer(waiter, &PortalReply::Cancelled));
            };
            p.selected = Some(handler);
            p.persist = persist;
            p.prepare_request = Some(waiter);
            p.own_files_check = Some(OwnFilesCheck::Walking { walk });
            p.wait_micros = 0;
            return OwnFilesCheckStart::Continue(DesktopAction::None);
        }
    }
    p.selected = Some(handler.clone());
    p.persist = persist;
    p.prepare_request = None;
    p.own_files_check = None;
    p.wait_micros = if p.external_selection {
        0
    } else {
        HANDOFF_WAIT
    };
    OwnFilesCheckStart::Continue(answer(waiter, &PortalReply::Selected { handler, persist }))
}

/// Restarts in-flight Flatpak own-files walks after a generation reload.
pub(super) fn restart_resource_open_walks(state: &mut DesktopState) {
    let running: BTreeSet<u64> =
        OPEN_WALKS.with(|walks| walks.borrow().iter().map(|walk| walk.walk).collect());
    let mut to_restart = Vec::new();
    for p in &generation_state(state).resource_open.pending {
        if let Some(OwnFilesCheck::Walking { walk }) = &p.own_files_check {
            if !running.contains(walk) {
                if let Resource::File { path, .. } = &p.question.resource {
                    to_restart.push((*walk, path.clone()));
                }
            }
        }
    }
    for (walk, path) in to_restart {
        if !start_open_walk_as(walk, path) {
            let (_, results) = mpsc::sync_channel(1);
            OPEN_WALKS.with(|walks| walks.borrow_mut().push(RunningOpenWalk { walk, results }));
        }
    }
}

/// Polls completed Flatpak own-files walks and either selects immediately or
/// shows the protected question card.
pub(super) fn poll_resource_open_walks(state: &mut DesktopState) -> DesktopAction {
    let standing: BTreeSet<u64> = generation_state(state)
        .resource_open
        .pending
        .iter()
        .filter_map(|p| match &p.own_files_check {
            Some(OwnFilesCheck::Walking { walk }) => Some(*walk),
            _ => None,
        })
        .collect();
    let results: Vec<(u64, OpenWalkOutcome)> = OPEN_WALKS.with(|walks| {
        let mut walks = walks.borrow_mut();
        let mut taken = Vec::new();
        walks.retain(|walk| {
            if !standing.contains(&walk.walk) {
                return false;
            }
            match walk.results.try_recv() {
                Ok(outcome) => {
                    taken.push((walk.walk, outcome));
                    false
                }
                Err(mpsc::TryRecvError::Empty) => true,
                Err(mpsc::TryRecvError::Disconnected) => {
                    taken.push((walk.walk, Err(())));
                    false
                }
            }
        });
        taken
    });
    if results.is_empty() {
        return DesktopAction::None;
    }
    let mut actions = Vec::new();
    for (walk, outcome) in results {
        let mut generation = owned_generation_state(state);
        let Some(index) = generation.resource_open.pending.iter().position(
            |p| matches!(p.own_files_check, Some(OwnFilesCheck::Walking { walk: w }) if w == walk),
        ) else {
            continue;
        };
        let action = match outcome {
            Ok((walked, standing)) => {
                let p = &mut generation.resource_open.pending[index];
                let sandbox_id = p
                    .selected
                    .as_ref()
                    .and_then(|h| h.sandbox.clone())
                    .unwrap_or_default();
                let write = p.question.writable;
                let covered = standing.is_free()
                    || own_files_covered(
                        state,
                        &ConfinedApplication::Flatpak {
                            application_id: sandbox_id.clone(),
                        },
                        &walked,
                        write,
                    );
                if covered {
                    let handler = p.selected.clone().expect("selected handler");
                    let persist = p.persist;
                    let waiter = p.prepare_request.take();
                    p.own_files_check = None;
                    p.wait_micros = if p.external_selection {
                        0
                    } else {
                        HANDOFF_WAIT
                    };
                    waiter.map_or(DesktopAction::None, |waiter| {
                        answer(waiter, &PortalReply::Selected { handler, persist })
                    })
                } else {
                    p.own_files_check = Some(OwnFilesCheck::Asked {
                        id: walk,
                        target: walked,
                        standing,
                        sandbox_id,
                        write,
                    });
                    p.wait_micros = 0;
                    DesktopAction::None
                }
            }
            Err(()) => {
                let p = generation.resource_open.pending.remove(index);
                desktop_actions(cancel_pending(p))
            }
        };
        write_generation_state(state, generation);
        actions.push(action);
    }
    desktop_actions(actions)
}

/// Every Flatpak resource-open request currently waiting on the protected card.
pub(super) fn own_files_open_questions(state: &DesktopState) -> Vec<OwnFilesOpenQuestion> {
    generation_state(state)
        .resource_open
        .pending
        .iter()
        .filter_map(|p| {
            let Some(OwnFilesCheck::Asked {
                id,
                target,
                standing,
                sandbox_id,
                write,
            }) = &p.own_files_check
            else {
                return None;
            };
            let program = p
                .selected
                .as_ref()
                .map(|h| h.name.clone())
                .unwrap_or_else(|| sandbox_id.clone());
            Some(OwnFilesOpenQuestion {
                id: *id,
                program: seeddesk_ui::hidden_characters::on_one_line(&program).into_owned(),
                sandbox_id: sandbox_id.clone(),
                target: target.clone(),
                standing: standing.clone(),
                write: *write,
            })
        })
        .collect()
}

/// Carries out the person's answer on a Flatpak opener protected card.
pub(super) fn decide_own_files_open(
    state: &mut DesktopState,
    id: u64,
    choice: seeddesk_core::camera_portal::CameraConsentChoice,
) -> DesktopAction {
    let allow = camera_choice_grants(choice);
    let remember = choice == seeddesk_core::camera_portal::CameraConsentChoice::RememberAllow;
    let mut generation = owned_generation_state(state);
    let Some(index) = generation.resource_open.pending.iter().position(
        |p| matches!(p.own_files_check, Some(OwnFilesCheck::Asked { id: qid, .. }) if qid == id),
    ) else {
        return DesktopAction::None;
    };
    let mut to_keep = None;
    let action = if allow {
        let p = &mut generation.resource_open.pending[index];
        if remember {
            if let Some(OwnFilesCheck::Asked {
                target,
                sandbox_id,
                write,
                ..
            }) = &p.own_files_check
            {
                to_keep = Some((
                    ConfinedApplication::Flatpak {
                        application_id: sandbox_id.clone(),
                    },
                    target.clone(),
                    *write,
                ));
            }
        }
        let handler = p.selected.clone().expect("selected handler");
        let persist = p.persist;
        let waiter = p.prepare_request.take();
        p.own_files_check = None;
        p.wait_micros = if p.external_selection {
            0
        } else {
            HANDOFF_WAIT
        };
        waiter.map_or(DesktopAction::None, |waiter| {
            answer(waiter, &PortalReply::Selected { handler, persist })
        })
    } else {
        let p = generation.resource_open.pending.remove(index);
        desktop_actions(cancel_pending(p))
    };
    write_generation_state(state, generation);
    if let Some((app, target, write)) = to_keep {
        keep_own_files(state, app, target, write);
    }
    action
}

#[cfg(test)]
struct TestOpenWalk {
    walk: u64,
    path: Vec<u8>,
    sender: Option<mpsc::SyncSender<OpenWalkOutcome>>,
}

#[cfg(test)]
#[derive(Default)]
struct TestOpenWalks {
    started: Vec<TestOpenWalk>,
    refuse_starts: bool,
}

#[cfg(test)]
thread_local! {
    static TEST_OPEN_WALKS: RefCell<TestOpenWalks> = RefCell::new(TestOpenWalks::default());
}

#[cfg(test)]
pub(super) fn test_open_walks() -> Vec<(u64, Vec<u8>)> {
    TEST_OPEN_WALKS.with(|walks| {
        walks
            .borrow()
            .started
            .iter()
            .map(|walk| (walk.walk, walk.path.clone()))
            .collect()
    })
}

#[cfg(test)]
pub(super) fn complete_test_open_walk(walk: u64, outcome: OpenWalkOutcome) {
    TEST_OPEN_WALKS.with(|walks| {
        let mut walks = walks.borrow_mut();
        let started = walks
            .started
            .iter_mut()
            .find(|started| started.walk == walk)
            .expect("the open walk was started");
        if let Some(sender) = started.sender.take() {
            let _ = sender.send(outcome);
        }
    });
}

#[cfg(test)]
pub(super) fn reset_open_walks_for_test() {
    TEST_OPEN_WALKS.with(|walks| *walks.borrow_mut() = TestOpenWalks::default());
    OPEN_WALKS.with(|walks| walks.borrow_mut().clear());
}

fn handoff_resource(
    original: &Resource,
    handler: &Handler,
    supplied: Resource,
) -> Result<Resource, &'static str> {
    if let Resource::File { directory, .. } = original {
        if handler.sandbox.is_some() {
            let Resource::Uri { uri } = supplied else {
                return Err("The sandboxed program needs the selected document grant.");
            };
            let path = std::str::from_utf8(&uri)
                .ok()
                .filter(|uri| uri.starts_with("file:///"))
                .and_then(|uri| seeddesk_ui::file_manager::local_uri(uri).ok())
                .filter(|path| wire::valid_path(path))
                .ok_or("The document service returned an invalid local file URI.")?;
            // File field codes receive the granted mount path; URI field
            // codes and D-Bus Open reuse the shared helper's file-to-URI path.
            return Ok(Resource::File {
                path,
                directory: *directory,
            });
        }
    }
    if &supplied != original {
        return Err("The resource changed before it was handed off.");
    }
    Ok(supplied)
}

pub(super) fn candidates(mime_type: &str, default: Option<&str>) -> Option<Vec<Handler>> {
    // This also schedules the existing asynchronous freshness check. Initial
    // catalog loading is distinct from a ready catalog with no usable handler.
    program::handler_types()?;
    Some(
        open_with::programs_for_type(mime_type, default)
            .into_iter()
            .filter(|p| p.takes_file)
            .filter_map(|p| {
                let kind = match p.kind {
                    open_with::OpenWithProgramKind::App => ProgramKind::App,
                    open_with::OpenWithProgramKind::Entry => ProgramKind::Entry,
                    _ => return None,
                };
                // Sandbox identity is installed desktop-file metadata, never guessed
                // from a public method's strings or a chooser's answer.
                let sandbox = if kind == ProgramKind::Entry {
                    let entry = program::cached_entry_launch(&p.program)?;
                    if entry.flatpak.is_none() && unsupported_sandbox(&entry) {
                        return None;
                    }
                    entry.flatpak
                } else {
                    None
                };
                let mut handler = Handler {
                    kind,
                    program: p.program,
                    name: p.name,
                    detail: p.detail,
                    claims: p.claims,
                    default: p.default,
                    sandbox,
                };
                // The Open With list has an implicit file fallback. A portal
                // opens automatically only with an actual resolved association;
                // otherwise the person is asked, as with an unusable default.
                handler.default = handler.default && actual_default(&handler, default);
                Some(handler)
            })
            .collect(),
    )
}
fn scheme_supported(scheme: &str, handlers: Option<&[Handler]>) -> Result<bool, &'static str> {
    if scheme.eq_ignore_ascii_case("file") {
        return Ok(false);
    }
    let handlers = handlers.ok_or(CATALOG_LOADING)?;
    Ok(handlers
        .iter()
        .any(|handler| handler.default || handler.claims))
}
fn actual_default(handler: &Handler, default: Option<&str>) -> bool {
    default.is_some_and(|default| match handler.kind {
        ProgramKind::App => {
            seeddesk_core::associations::same_program(default, &handler.association_id())
        }
        ProgramKind::Entry => {
            program::launch_key(default) == program::launch_key(&handler.association_id())
        }
    })
}

fn source(request: u64, token: Option<&str>) -> LaunchActivationSource {
    match token {
        Some(token) => LaunchActivationSource::DesktopServiceRequestWithToken {
            request,
            token: token.to_owned(),
        },
        None => LaunchActivationSource::DesktopServiceRequest { request },
    }
}
pub(super) fn handoff_source(
    request: u64,
    token: Option<&str>,
    chooser_confirmed: bool,
) -> LaunchActivationSource {
    if chooser_confirmed && token.is_none() {
        LaunchActivationSource::Background
    } else {
        source(request, token)
    }
}

/// These wrappers are detected only to refuse an unsupported sandbox. They
/// never confer authority or supply an application identity.
fn unsupported_sandbox(entry: &program::Application) -> bool {
    let (arguments, _) =
        program::exec_arguments_for_file(&entry.exec, entry.exec_context(), b"/unused");
    arguments.first().is_some_and(|argument| {
        let name = argument.rsplit(|b| *b == b'/').next().unwrap_or(argument);
        matches!(name, b"flatpak" | b"snap" | b"bwrap" | b"firejail")
    })
}

fn launch_chooser(
    state: &DesktopState,
    p: &Pending,
    request: u64,
) -> Result<DesktopAction, String> {
    let applications = catalog_applications();
    let application = applications
        .iter()
        .find(|a| a.id == FILE_EXPLORER_APPLICATION_ID)
        .ok_or("File Explorer is not available to ask which application to use.")?;
    let parameters = BTreeMap::from([(
        DESKTOP_REQUEST_PARAMETER.to_owned(),
        p.ticket.as_bytes().to_vec(),
    )]);
    validate_launch_parameters(&repository_program_spec(application), &parameters)
        .map_err(|_| "File Explorer cannot receive this application choice.")?;
    let rectangle = application_placement(
        state.pointer,
        &sized_outputs(state),
        application.width,
        application.height,
    )
    .ok_or("No display is available for the application choice.")?;
    // A token intended for the final handler must not be consumed by the
    // chooser. The broker may authorize this separate question only from fresh
    // input evidence on the authenticated requesting launch.
    Ok(launch_application_from_service(
        &application.id,
        rectangle,
        LaunchSize::Desktop,
        parameters,
        request,
    ))
}

fn launch_resource(
    state: &DesktopState,
    request: u64,
    handler: &Handler,
    resource: &Resource,
    token: Option<&str>,
    chooser_confirmed: bool,
) -> Result<DesktopAction, String> {
    let source = handoff_source(request, token, chooser_confirmed);
    match handler.kind {
        ProgramKind::App => {
            let Resource::File { path, .. } = resource else {
                return Err("This application cannot receive links.".into());
            };
            let applications = catalog_applications();
            let application = open_with::app_for_program(&applications, &handler.program)
                .filter(|a| a.open_path && !a.noninteractive)
                .ok_or("That application is no longer available.")?;
            let parameters =
                BTreeMap::from([(REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(), path.clone())]);
            validate_launch_parameters(&repository_program_spec(application), &parameters)
                .map_err(|_| "The file cannot be passed to that application.")?;
            let rectangle = application_placement(
                state.pointer,
                &sized_outputs(state),
                application.width,
                application.height,
            )
            .ok_or("No display is available to open the application.")?;
            Ok(launch_application_with_activation_source(
                &application.id,
                rectangle,
                LaunchSize::Desktop,
                parameters,
                LaunchActivationTarget::RegisteredApplication,
                source,
            ))
        }
        ProgramKind::Entry => {
            let entry = program::cached_entry_launch(&handler.program)
                .ok_or("That program is no longer installed.")?;
            if entry.flatpak != handler.sandbox {
                return Err(
                    "The selected program changed before the resource was handed off.".into(),
                );
            }
            if entry.flatpak.is_none() && unsupported_sandbox(&entry) {
                return Err(
                    "This application's sandbox cannot receive the resource safely.".into(),
                );
            }
            let output = open_with::output_under_pointer(state)
                .ok_or("No display is available to open the program.")?;
            let resource = match resource {
                Resource::File { path, .. } => open_with::OpenWithResource::File(path),
                Resource::Uri { uri } => open_with::OpenWithResource::Link(uri),
            };
            let (mut action, took) =
                open_with::entry_launch_action(&entry, resource, output, request)
                    .ok_or("The program could not receive this resource.")?;
            if !took {
                return Err("That program does not accept this kind of resource.".into());
            }
            replace_source(&mut action, &source);
            Ok(action)
        }
    }
}
fn replace_source(action: &mut DesktopAction, source: &LaunchActivationSource) {
    match action {
        DesktopAction::LaunchApplication {
            activation_source, ..
        } => *activation_source = source.clone(),
        DesktopAction::Batch { actions } => {
            for action in actions {
                replace_source(action, source)
            }
        }
        _ => {}
    }
}

#[cfg(test)]
fn persistence_types(mime_type: &str) -> Vec<String> {
    vec![mime_type.to_owned()]
}

#[cfg(test)]
mod tests {
    use super::*;
    fn instance() -> DesktopApplicationInstance {
        DesktopApplicationInstance::Launch { serial: 7 }
    }
    fn pending() -> Pending {
        let process = seeddesk_core::desktop_protocol::DesktopServiceProcess {
            pid: 42,
            start_ticks: 1,
            program: "test".into(),
        };
        let handler = Handler {
            kind: ProgramKind::Entry,
            program: "org.example.Viewer".into(),
            name: "Viewer".into(),
            detail: String::new(),
            claims: true,
            default: false,
            sandbox: None,
        };
        Pending {
            handle: "/org/freedesktop/portal/desktop/request/1_2/token".into(),
            application: "test".into(),
            instance: instance(),
            origin: DesktopServiceOrigin {
                installed_program: Default::default(),
                confined_application: None,
                peer: process.clone(),
                delegated: Some(process),
                bus_application_id: None,
                service_context: BTreeMap::new(),
            },
            prepare_request: Some(10),
            question: Question {
                resource: Resource::Uri {
                    uri: b"https://example.test/a%2Fb?x=1&y=2".to_vec(),
                },
                mime_type: "x-scheme-handler/https".into(),
                handlers: vec![handler],
                writable: false,
                omitted: 0,
                remember: Default::default(),
            },
            ticket: "resource-choice:0123456789abcdef0123456789abcdef".into(),
            window: None,
            completion: None,
            selected: None,
            persist: false,
            reveal: false,
            activation_token: None,
            handed_off: false,
            external_selection: false,
            published_resource: None,
            own_files_check: None,
            wait_micros: CLAIM_WAIT,
        }
    }
    fn choice(p: &Pending, operation: ChoiceOperation) -> Vec<u8> {
        serde_json::to_vec(&ChoiceCall {
            service: wire::CHOICE_SERVICE.into(),
            version: wire::VERSION,
            ticket: p.ticket.clone(),
            operation,
        })
        .unwrap()
    }
    fn portal(p: &Pending, operation: PortalOperation) -> Vec<u8> {
        serde_json::to_vec(&PortalCall {
            service: wire::PORTAL_SERVICE.into(),
            version: wire::VERSION,
            handle: p.handle.clone(),
            operation,
        })
        .unwrap()
    }
    fn reply(action: DesktopAction) -> PortalReply {
        let DesktopAction::AnswerDesktopServiceRequest { body, .. } = action else {
            panic!("one policy reply expected")
        };
        serde_json::from_slice(&body).unwrap()
    }
    #[test]
    fn external_selection_reuses_the_chooser_but_public_opening_cannot_consume_it() {
        let mut state = super::super::tests::desk_state();
        let mut policy = ResourceOpenState::default();
        let mut p = pending();
        p.question.handlers[0].default = true;
        let action = policy.prepare_external_selection(
            &mut state,
            10,
            p.application.clone(),
            p.instance,
            p.origin.clone(),
            p.handle.clone(),
            p.question.clone(),
            Some("original-token".into()),
        );
        assert!(matches!(
            reply(action),
            PortalReply::Selected { persist: false, .. }
        ));
        let selection = policy
            .external_selection(&p.application, p.instance, &p.origin, &p.handle)
            .unwrap();
        assert_eq!(selection.handler, p.question.handlers[0]);
        assert_eq!(
            selection.activation_token.as_deref(),
            Some("original-token")
        );
        assert!(!selection.confirmed);
        for operation in [
            PortalOperation::Handoff {
                resource: p.question.resource.clone(),
            },
            PortalOperation::HandoffReceipt {
                resource: p.question.resource.clone(),
            },
            PortalOperation::Complete {
                saved: false,
                warning: None,
            },
            PortalOperation::Cancel,
            PortalOperation::Fail {
                reason: "forged completion".into(),
            },
        ] {
            let action = policy.handle_portal(
                &mut state,
                11,
                p.application.clone(),
                p.instance,
                p.origin.clone(),
                &portal(&p, operation),
                false,
                |_, _, _, _, _, _, _| panic!("external choice reached ordinary dispatch"),
            );
            assert!(matches!(reply(action), PortalReply::Unavailable { .. }));
            assert_eq!(policy.pending.len(), 1);
            assert!(!policy.pending[0].handed_off);
        }
        let mut foreign = p.origin.clone();
        foreign.peer.start_ticks += 1;
        assert!(policy
            .external_selection(&p.application, p.instance, &foreign, &p.handle)
            .is_none());
        assert!(!policy.complete_external_selection(
            &p.application,
            p.instance,
            &foreign,
            &p.handle,
            true,
            false,
            None
        ));
        policy.cancel_external_selection(&p.application, p.instance, &foreign, &p.handle);
        assert_eq!(policy.pending.len(), 1);
        policy.validate().unwrap();
        assert!(policy.complete_external_selection(
            &p.application,
            p.instance,
            &p.origin,
            &p.handle,
            true,
            false,
            None
        ));
        assert!(!policy.active());
    }

    #[test]
    fn external_choice_cancellation_and_completion_keep_exact_origin_and_reload_identity() {
        let mut p = pending();
        p.external_selection = true;
        p.window = Some(DesktopApplicationInstance::Launch { serial: 99 });
        let mut policy = ResourceOpenState {
            pending: vec![p.clone()],
        };
        // The real shared selection replaces the source token with the
        // chooser's current confirmation and reports it to the waiting helper.
        policy.handle_choice(
            11,
            FILE_EXPLORER_APPLICATION_ID,
            p.window.unwrap(),
            &choice(
                &p,
                ChoiceOperation::Select {
                    kind: ProgramKind::Entry,
                    program: p.question.handlers[0].program.clone(),
                    persist: true,
                    activation_token: Some("chooser-token".into()),
                },
            ),
            false,
        );
        policy.validate().unwrap();
        let checkpoint = serde_json::to_vec(&policy).unwrap();
        let mut restored: ResourceOpenState = serde_json::from_slice(&checkpoint).unwrap();
        restored.validate().unwrap();
        let selection = restored
            .external_selection(&p.application, p.instance, &p.origin, &p.handle)
            .unwrap();
        assert!(selection.persist && selection.confirmed);
        assert_eq!(selection.activation_token.as_deref(), Some("chooser-token"));
        assert!(restored.complete_external_selection(
            &p.application,
            p.instance,
            &p.origin,
            &p.handle,
            true,
            true,
            None
        ));
        restored.validate().unwrap();
        assert!(!restored.complete_external_selection(
            &p.application,
            p.instance,
            &p.origin,
            &p.handle,
            true,
            true,
            None
        ));
        assert!(matches!(
            restored.pending[0].completion,
            Some(ChoiceReply::Completed { saved: true, .. })
        ));
        // An unadopted completion restores only the earlier authority. It
        // creates no launch receipt and preserves the exact chooser instance.
        let rejected: ResourceOpenState = serde_json::from_slice(&checkpoint).unwrap();
        assert!(!rejected.pending[0].handed_off);
        assert_eq!(rejected.pending[0].window, p.window);
        let mut foreign = p.origin.clone();
        foreign.delegated.as_mut().unwrap().start_ticks += 1;
        assert!(restored
            .external_selection(&p.application, p.instance, &foreign, &p.handle)
            .is_none());
        restored.cancel_external_selection(&p.application, p.instance, &foreign, &p.handle);
        assert!(restored.active());
        restored.cancel_external_selection(&p.application, p.instance, &p.origin, &p.handle);
        assert!(!restored.active());
    }
    #[test]
    fn chooser_binds_ticket_to_instance_and_selection_never_persists() {
        let mut p = pending();
        p.activation_token = Some("original-request-token".into());
        let mut policy = ResourceOpenState {
            pending: vec![p.clone()],
        };
        let claim = choice(&p, ChoiceOperation::Claim);
        policy.handle_choice(11, FILE_EXPLORER_APPLICATION_ID, instance(), &claim, false);
        let foreign = DesktopApplicationInstance::Launch { serial: 8 };
        policy.handle_choice(
            12,
            FILE_EXPLORER_APPLICATION_ID,
            foreign,
            &choice(
                &p,
                ChoiceOperation::Select {
                    kind: ProgramKind::Entry,
                    program: "org.example.Viewer".into(),
                    persist: true,
                    activation_token: Some("forged-token".into()),
                },
            ),
            false,
        );
        assert_eq!(
            policy.pending[0].activation_token.as_deref(),
            Some("original-request-token")
        );
        let action = policy.handle_choice(
            12,
            FILE_EXPLORER_APPLICATION_ID,
            foreign,
            &choice(&p, ChoiceOperation::Cancel),
            false,
        );
        assert!(matches!(
            action,
            DesktopAction::AnswerDesktopServiceRequest { .. }
        ));
        assert_eq!(policy.pending.len(), 1);
        policy.handle_choice(
            13,
            FILE_EXPLORER_APPLICATION_ID,
            instance(),
            &choice(
                &p,
                ChoiceOperation::Select {
                    kind: ProgramKind::Entry,
                    program: "org.example.Viewer".into(),
                    persist: true,
                    activation_token: Some("exact-confirmation-token".into()),
                },
            ),
            false,
        );
        assert!(policy.pending[0].persist);
        assert_eq!(
            policy.pending[0].activation_token.as_deref(),
            Some("exact-confirmation-token")
        );
        assert!(!policy.pending[0].handed_off);
        assert_eq!(policy.pending[0].prepare_request, None);
        policy.validate().unwrap();
    }
    #[test]
    fn cancellation_and_manual_claim_deadline_retire_exact_pending_owner() {
        let p = pending();
        let mut policy = ResourceOpenState {
            pending: vec![p.clone()],
        };
        assert!(matches!(policy.request_closed(99), DesktopAction::None));
        assert_eq!(policy.pending.len(), 1);
        policy.advance(false, CLAIM_WAIT - 1);
        assert_eq!(policy.pending.len(), 1);
        policy.advance(false, 1);
        assert_eq!(policy.pending.len(), 0);
        policy.pending.push(p);
        policy.advance(true, 0);
        assert!(policy.pending.is_empty());
    }
    #[test]
    fn migrated_resource_state_rejects_duplicate_tickets_and_foreign_handlers() {
        let p = pending();
        let mut policy = ResourceOpenState {
            pending: vec![p.clone()],
        };
        policy.validate().unwrap();
        policy.pending.push(p);
        assert!(policy.validate().is_err());
        policy.pending.pop();
        let mut handler = policy.pending[0].question.handlers[0].clone();
        handler.program = "foreign".into();
        policy.pending[0].selected = Some(handler);
        assert!(policy.validate().is_err());
    }
    #[test]
    fn handoff_requires_original_owner_exact_resource_and_positive_dispatch_before_completion() {
        let mut p = pending();
        p.question.resource = Resource::File {
            path: b"/home/test/document".to_vec(),
            directory: false,
        };
        p.question.mime_type = "application/octet-stream".into();
        p.selected = Some(p.question.handlers[0].clone());
        p.prepare_request = None;
        p.window = Some(instance());
        p.persist = true;
        p.reveal = true;
        let mut policy = ResourceOpenState {
            pending: vec![p.clone()],
        };
        let mut state = super::super::tests::desk_state();
        let complete = portal(
            &p,
            PortalOperation::Complete {
                saved: true,
                warning: None,
            },
        );
        let result = policy.handle_portal(
            &mut state,
            11,
            p.application.clone(),
            p.instance,
            p.origin.clone(),
            &complete,
            false,
            |_, _, _, _, _, _, _| panic!("completion never launches"),
        );
        assert!(matches!(reply(result), PortalReply::Unavailable { .. }));
        assert!(!policy.pending[0].handed_off);
        let handoff = portal(
            &p,
            PortalOperation::Handoff {
                resource: p.question.resource.clone(),
            },
        );
        let mut foreign = p.origin.clone();
        foreign.delegated.as_mut().unwrap().start_ticks += 1;
        let result = policy.handle_portal(
            &mut state,
            12,
            p.application.clone(),
            p.instance,
            foreign,
            &handoff,
            false,
            |_, _, _, _, _, _, _| panic!("foreign caller cannot launch"),
        );
        assert!(matches!(reply(result), PortalReply::Unavailable { .. }));
        let result = policy.handle_portal(
            &mut state,
            13,
            p.application.clone(),
            p.instance,
            p.origin.clone(),
            &handoff,
            false,
            |_, _, _, _, _, _, _| Ok(DesktopAction::None),
        );
        assert!(matches!(reply(result), PortalReply::Unavailable { .. }));
        assert!(!policy.pending[0].handed_off);
        policy.handle_portal(
            &mut state,
            14,
            p.application.clone(),
            p.instance,
            p.origin.clone(),
            &handoff,
            false,
            |_, _, _, _, _, path, _| {
                assert_eq!(path, PathBuf::from("/home/test/document"));
                Ok(DesktopAction::SendDesktopServiceEvent {
                    request: 90,
                    body: b"handoff".to_vec(),
                })
            },
        );
        assert!(policy.pending[0].handed_off);
        assert!(matches!(
            reply(policy.handle_portal(
                &mut state,
                15,
                p.application.clone(),
                p.instance,
                p.origin.clone(),
                &complete,
                false,
                |_, _, _, _, _, _, _| panic!()
            )),
            PortalReply::Accepted
        ));
        assert!(matches!(
            policy.pending[0].completion,
            Some(ChoiceReply::Completed { saved: true, .. })
        ));
        assert!(matches!(
            reply(policy.handle_portal(
                &mut state,
                16,
                p.application.clone(),
                p.instance,
                p.origin.clone(),
                &handoff,
                false,
                |_, _, _, _, _, _, _| panic!("handoff is once only")
            )),
            PortalReply::HandedOff { .. }
        ));
    }
    #[test]
    fn handoff_receipts_bind_exact_principal_resource_and_recipe_without_relaunch() {
        let mut p = pending();
        p.question.resource = Resource::File {
            path: b"/home/test/document".to_vec(),
            directory: false,
        };
        p.question.mime_type = "application/octet-stream".into();
        p.question.handlers = vec![Handler {
            kind: ProgramKind::App,
            program: FILE_EXPLORER_APPLICATION_ID.into(),
            name: "File Explorer".into(),
            detail: String::new(),
            claims: true,
            default: true,
            sandbox: None,
        }];
        p.selected = Some(p.question.handlers[0].clone());
        p.prepare_request = None;
        p.activation_token = Some("original-token".into());
        let mut policy = ResourceOpenState {
            pending: vec![p.clone()],
        };
        let mut state = super::super::tests::desk_state();
        let mut explorer = super::super::tests::catalog_app(FILE_EXPLORER_APPLICATION_ID, 800, 600);
        explorer.open_path = true;
        let _catalog = super::super::tests::hold_catalog(vec![explorer]);
        let probe = portal(
            &p,
            PortalOperation::HandoffReceipt {
                resource: p.question.resource.clone(),
            },
        );
        let result = policy.handle_portal(
            &mut state,
            20,
            p.application.clone(),
            p.instance,
            p.origin.clone(),
            &probe,
            false,
            |_, _, _, _, _, _, _| panic!("a probe must not publish a launch"),
        );
        assert!(matches!(reply(result), PortalReply::Unavailable { .. }));
        let publish = portal(
            &p,
            PortalOperation::Handoff {
                resource: p.question.resource.clone(),
            },
        );
        let first = policy.handle_portal(
            &mut state,
            21,
            p.application.clone(),
            p.instance,
            p.origin.clone(),
            &publish,
            false,
            |_, _, _, _, _, _, _| panic!("ordinary file launch does not reveal"),
        );
        let DesktopAction::Batch { actions } = first else {
            panic!("launch then receipt")
        };
        assert_eq!(
            actions
                .iter()
                .filter(|a| matches!(a, DesktopAction::LaunchApplication { .. }))
                .count(),
            1
        );
        assert!(actions.iter().any(|a| matches!(a, DesktopAction::LaunchApplication { activation_source: LaunchActivationSource::DesktopServiceRequestWithToken { request: 21, token }, .. } if token == "original-token")));
        // Drop the first acknowledgement as if its transport disappeared.
        let remaining = policy.pending[0].wait_micros;
        for body in [&probe, &publish] {
            let result = policy.handle_portal(
                &mut state,
                22,
                p.application.clone(),
                p.instance,
                p.origin.clone(),
                body,
                false,
                |_, _, _, _, _, _, _| panic!("a retry cannot dispatch or redeem a second token"),
            );
            assert!(matches!(
                result,
                DesktopAction::AnswerDesktopServiceRequest { .. }
            ));
            assert!(matches!(reply(result), PortalReply::HandedOff { .. }));
            assert_eq!(
                policy.pending[0].wait_micros, remaining,
                "probes never renew expiry"
            );
        }
        let altered = portal(
            &p,
            PortalOperation::HandoffReceipt {
                resource: Resource::File {
                    path: b"/different".to_vec(),
                    directory: false,
                },
            },
        );
        let mut foreign = p.origin.clone();
        foreign.delegated.as_mut().unwrap().start_ticks += 1;
        for (application, instance, origin, body) in [
            ("other".to_owned(), p.instance, p.origin.clone(), &probe),
            (
                p.application.clone(),
                DesktopApplicationInstance::Launch { serial: 999 },
                p.origin.clone(),
                &probe,
            ),
            (p.application.clone(), p.instance, foreign, &probe),
            (
                p.application.clone(),
                p.instance,
                p.origin.clone(),
                &altered,
            ),
        ] {
            let result = policy.handle_portal(
                &mut state,
                23,
                application,
                instance,
                origin,
                body,
                false,
                |_, _, _, _, _, _, _| panic!("foreign or changed receipt cannot dispatch"),
            );
            assert!(matches!(reply(result), PortalReply::Unavailable { .. }));
        }
        let restored: ResourceOpenState =
            serde_json::from_slice(&serde_json::to_vec(&policy).unwrap()).unwrap();
        restored.validate().unwrap();
        let mut forged = restored;
        forged.pending[0].published_resource = Some(Resource::File {
            path: b"/different".to_vec(),
            directory: false,
        });
        assert!(forged.validate().is_err());
        let close = portal(&p, PortalOperation::Cancel);
        policy.handle_portal(
            &mut state,
            24,
            p.application.clone(),
            p.instance,
            p.origin.clone(),
            &close,
            false,
            |_, _, _, _, _, _, _| panic!("close cannot dispatch"),
        );
        let result = policy.handle_portal(
            &mut state,
            25,
            p.application,
            p.instance,
            p.origin,
            &probe,
            false,
            |_, _, _, _, _, _, _| panic!("a retired receipt cannot dispatch"),
        );
        assert!(matches!(reply(result), PortalReply::Unavailable { .. }));
    }
    #[test]
    fn activation_source_retains_supplied_capability_and_tokenless_correlation() {
        assert!(valid_activation(Some(&"a".repeat(512))));
        for token in [
            "a".repeat(513),
            "has space".into(),
            "nonascii-ü".into(),
            String::new(),
        ] {
            assert!(!valid_activation(Some(&token)));
        }
        assert_eq!(
            source(27, Some("original-token")),
            LaunchActivationSource::DesktopServiceRequestWithToken {
                request: 27,
                token: "original-token".into()
            }
        );
        assert_eq!(
            source(28, None),
            LaunchActivationSource::DesktopServiceRequest { request: 28 }
        );
        assert_eq!(
            handoff_source(29, None, true),
            LaunchActivationSource::Background
        );
        assert_eq!(
            handoff_source(29, Some("chooser-token"), true),
            LaunchActivationSource::DesktopServiceRequestWithToken {
                request: 29,
                token: "chooser-token".into()
            }
        );
    }
    #[test]
    fn portal_always_changes_only_the_association_of_the_current_resource() {
        for mime in [
            "x-scheme-handler/http",
            "x-scheme-handler/https",
            "text/plain",
        ] {
            assert_eq!(persistence_types(mime), vec![mime.to_owned()]);
        }
    }
    #[test]
    fn scheme_support_requires_an_actual_handler_and_always_excludes_file() {
        let mut handler = pending().question.handlers.remove(0);
        assert_eq!(
            scheme_supported("https", Some(std::slice::from_ref(&handler))),
            Ok(true)
        );
        assert_eq!(
            scheme_supported("FILE", Some(std::slice::from_ref(&handler))),
            Ok(false)
        );
        handler.claims = false;
        assert_eq!(
            scheme_supported("unknown", Some(std::slice::from_ref(&handler))),
            Ok(false)
        );
        handler.default = true;
        assert_eq!(scheme_supported("custom", Some(&[handler])), Ok(true));
        assert_eq!(scheme_supported("custom", Some(&[])), Ok(false));
    }
    #[test]
    fn scheme_support_distinguishes_loading_from_a_ready_catalog_without_handlers() {
        assert_eq!(scheme_supported("https", None), Err(CATALOG_LOADING));
        assert_eq!(scheme_supported("https", Some(&[])), Ok(false));
        assert_eq!(scheme_supported("FILE", None), Ok(false));
    }
    #[test]
    fn document_grants_launch_path_and_uri_handlers_with_the_exact_decoded_file() {
        let mut handler = pending().question.handlers.remove(0);
        handler.sandbox = Some("org.example.Viewer".into());
        let original = Resource::File {
            path: b"/original/file".to_vec(),
            directory: false,
        };
        let path = b"/run/user/1000/doc/abcd/name \xff$&%.txt";
        let uri = program::file_uri(path);
        let granted = handoff_resource(
            &original,
            &handler,
            Resource::Uri {
                uri: uri.as_bytes().to_vec(),
            },
        )
        .unwrap();
        let Resource::File { path: decoded, .. } = granted else {
            panic!("a document grant is a file resource for launch field codes")
        };
        assert_eq!(decoded, path);
        for (field, argument) in [("%f", path.as_slice()), ("%u", uri.as_bytes())] {
            let entry = program::Application {
                name: "Viewer".into(),
                detail: String::new(),
                icon: String::new(),
                categories: Vec::new(),
                search: String::new(),
                command: vec!["/test-viewer".into()],
                desktop_id: "org.example.Viewer".into(),
                desktop_file: None,
                dbus_name: None,
                terminal: false,
                directory: None,
                actions: Vec::new(),
                exec: format!("/test-viewer {field}"),
                mime_types: vec!["text/plain".into()],
                takes_file: true,
                exec_arg: None,
                flatpak: handler.sandbox.clone(),
            };
            let output = ShellOutput::sized(Rect {
                x: 0,
                y: 0,
                width: 800,
                height: 600,
            });
            let (action, took) = open_with::entry_launch_action(
                &entry,
                open_with::OpenWithResource::File(&decoded),
                output,
                23,
            )
            .unwrap();
            assert!(took);
            let DesktopAction::LaunchApplication { parameters, .. } = action else {
                panic!("the installed file handler produces a launch")
            };
            let mut expected = b"exec '/test-viewer' ".to_vec();
            expected.extend_from_slice(&shell_quoted_bytes(argument));
            assert_eq!(
                parameters[DESKTOP_ENTRY_COMMAND_PARAMETER], expected,
                "{field}"
            );
        }
        for uri in [
            "file://remote/tmp/a",
            "file:///tmp/a?query",
            "file:///tmp/%00",
            "file:///a/../b",
        ] {
            assert!(handoff_resource(
                &original,
                &handler,
                Resource::Uri {
                    uri: uri.as_bytes().to_vec()
                }
            )
            .is_err());
        }
        let link = Resource::Uri {
            uri: b"https://example.test/a%2Fb?q=$HOME&x=1".to_vec(),
        };
        assert_eq!(
            handoff_resource(&link, &handler, link.clone()).unwrap(),
            link
        );
    }
    #[test]
    fn tokenless_bound_chooser_selection_clears_original_foreground_capability() {
        let mut p = pending();
        p.activation_token = Some("original-request-token".into());
        p.window = Some(instance());
        let mut policy = ResourceOpenState {
            pending: vec![p.clone()],
        };
        policy.handle_choice(
            14,
            FILE_EXPLORER_APPLICATION_ID,
            instance(),
            &choice(
                &p,
                ChoiceOperation::Select {
                    kind: ProgramKind::Entry,
                    program: "org.example.Viewer".into(),
                    persist: false,
                    activation_token: None,
                },
            ),
            false,
        );
        assert_eq!(policy.pending[0].activation_token, None);
        assert_eq!(
            handoff_source(
                14,
                policy.pending[0].activation_token.as_deref(),
                policy.pending[0].window.is_some()
            ),
            LaunchActivationSource::Background
        );
    }
    /// Confined callers auto-open their own files only via per-app+type Always (`default`), while
    /// links and unconfined callers keep the shared default.
    /// Types that run code are always prompted without offering Always.
    #[test]
    fn a_confined_callers_file_is_asked_about_unless_remembered_for_it() {
        let _catalog = super::super::tests::hold_catalog(vec![{
            let mut app = super::super::tests::catalog_app(FILE_EXPLORER_APPLICATION_ID, 800, 600);
            app.open_path = true;
            app
        }]);
        let installed = program::hold_test_catalog();
        let scratch = tempfile::tempdir().unwrap();
        seeddesk_atomic_file::write(
            scratch.path().join("org.example.Runner.desktop"),
            "[Desktop Entry]\nType=Application\nName=Runner\nExec=/bin/sh %f\n\
             MimeType=application/x-executable;text/plain;x-scheme-handler/https;\n",
        )
        .unwrap();
        installed.publish(scratch.path());
        assert!(program::handler_types().is_some());
        let mut state = super::super::tests::desk_state();
        let p = pending();
        let file = |directory: bool| Resource::File {
            path: b"/home/person/.var/app/org.example.Sandboxed/run".to_vec(),
            directory,
        };
        let prepare = |policy: &mut ResourceOpenState,
                       state: &mut DesktopState,
                       token: &str,
                       resource: Resource,
                       mime_type: &str,
                       caller: Option<&str>| {
            let mut p = p.clone();
            p.handle = format!("/org/freedesktop/portal/desktop/request/1_2/{token}");
            let body = portal(
                &p,
                PortalOperation::Prepare {
                    resource,
                    mime_type: mime_type.into(),
                    default: Some("org.example.Runner.desktop".into()),
                    ask: false,
                    writable: false,
                    reveal: false,
                    activation_token: None,
                    caller: caller.map(str::to_owned),
                    runs_when_opened: false,
                    remember_file: false,
                },
            );
            policy.handle_portal(
                state,
                30,
                p.application.clone(),
                p.instance,
                p.origin.clone(),
                &body,
                false,
                |_, _, _, _, _, _, _| panic!("opening a file never reveals it"),
            )
        };
        let selected = |action: DesktopAction| {
            let DesktopAction::AnswerDesktopServiceRequest { body, .. } = action else {
                return None;
            };
            match serde_json::from_slice(&body).unwrap() {
                PortalReply::Selected { handler, .. } => Some(handler.program),
                _ => None,
            }
        };
        let sandboxed = Some("org.example.Sandboxed");

        // The person's Always for this application and type opens it.
        let mut policy = ResourceOpenState::default();
        let action = prepare(
            &mut policy,
            &mut state,
            "remembered",
            file(false),
            "text/plain",
            sandboxed,
        );
        assert!(selected(action).is_some_and(|program| program.starts_with("org.example.Runner")));
        assert_eq!(
            policy.pending[0].question.remember,
            wire::Remember::Caller {
                application: "org.example.Sandboxed".into()
            }
        );

        // An executable from a confined caller is asked about even with a
        // default, and its question offers no Always.
        let mut policy = ResourceOpenState::default();
        let action = prepare(
            &mut policy,
            &mut state,
            "executable",
            file(false),
            "application/x-executable",
            sandboxed,
        );
        assert_eq!(selected(action), None);
        let asked = policy.pending[0].clone();
        assert_eq!(asked.question.remember, wire::Remember::Never);
        assert!(asked.prepare_request.is_some() && asked.selected.is_none());
        policy.handle_choice(
            31,
            FILE_EXPLORER_APPLICATION_ID,
            instance(),
            &choice(&asked, ChoiceOperation::Claim),
            false,
        );
        let action = policy.handle_choice(
            32,
            FILE_EXPLORER_APPLICATION_ID,
            instance(),
            &choice(
                &asked,
                ChoiceOperation::Select {
                    kind: ProgramKind::Entry,
                    program: asked.question.handlers[0].program.clone(),
                    persist: true,
                    activation_token: None,
                },
            ),
            false,
        );
        let replies = match action {
            DesktopAction::Batch { actions } => actions,
            other => vec![other],
        };
        assert!(replies.iter().any(|action| matches!(
            action,
            DesktopAction::AnswerDesktopServiceRequest { request: 30, body }
                if matches!(
                    serde_json::from_slice(body).unwrap(),
                    PortalReply::Selected { persist: false, .. }
                )
        )));
        assert!(!policy.pending[0].persist);
        policy.validate().unwrap();

        // The same executable from a program that runs unconfined keeps the
        // shared default, as does a link and a folder.
        let mut policy = ResourceOpenState::default();
        let action = prepare(
            &mut policy,
            &mut state,
            "unconfined",
            file(false),
            "application/x-executable",
            None,
        );
        assert!(selected(action).is_some_and(|program| program.starts_with("org.example.Runner")));
        assert_eq!(policy.pending[0].question.remember, wire::Remember::Default);

        // A confined caller is only ever named for its own file.
        for (resource, mime_type) in [
            (
                Resource::Uri {
                    uri: b"https://example.test/".to_vec(),
                },
                "x-scheme-handler/https",
            ),
            (file(true), "inode/directory"),
        ] {
            let mut policy = ResourceOpenState::default();
            let action = prepare(
                &mut policy,
                &mut state,
                "named",
                resource,
                mime_type,
                sandboxed,
            );
            assert!(matches!(reply(action), PortalReply::Unavailable { .. }));
            assert!(!policy.active());
        }
    }
    /// Files executed by their usual program always prompt without Always regardless of caller or
    /// machine default.
    /// When asked via the session's own opener, the pick is remembered for that one file only.
    #[test]
    fn a_file_its_usual_program_runs_is_always_asked_about_without_always() {
        let _catalog = super::super::tests::hold_catalog(vec![{
            let mut app = super::super::tests::catalog_app(FILE_EXPLORER_APPLICATION_ID, 800, 600);
            app.open_path = true;
            app
        }]);
        let installed = program::hold_test_catalog();
        let scratch = tempfile::tempdir().unwrap();
        seeddesk_atomic_file::write(
            scratch.path().join("org.example.Wine.desktop"),
            "[Desktop Entry]\nType=Application\nName=Wine\nExec=/bin/sh %f\n\
             MimeType=application/x-msdownload;\n",
        )
        .unwrap();
        installed.publish(scratch.path());
        assert!(program::handler_types().is_some());
        let mut state = super::super::tests::desk_state();
        let p = pending();
        let file = |directory: bool| Resource::File {
            path: b"/home/person/Desktop/setup.exe".to_vec(),
            directory,
        };
        let prepare = |policy: &mut ResourceOpenState,
                       state: &mut DesktopState,
                       token: &str,
                       resource: Resource,
                       caller: Option<&str>,
                       remember_file: bool| {
            let mut p = p.clone();
            p.handle = format!("/org/freedesktop/portal/desktop/request/1_2/{token}");
            let directory = matches!(
                resource,
                Resource::File {
                    directory: true,
                    ..
                }
            );
            let body = portal(
                &p,
                PortalOperation::Prepare {
                    resource,
                    mime_type: if directory {
                        "inode/directory".into()
                    } else {
                        "application/x-msdownload".into()
                    },
                    default: Some("org.example.Wine.desktop".into()),
                    ask: false,
                    writable: false,
                    reveal: false,
                    activation_token: None,
                    caller: caller.map(str::to_owned),
                    runs_when_opened: true,
                    remember_file,
                },
            );
            policy.handle_portal(
                state,
                40,
                p.application.clone(),
                p.instance,
                p.origin.clone(),
                &body,
                false,
                |_, _, _, _, _, _, _| panic!("opening a file never reveals it"),
            )
        };
        let asked_without_always = |policy: &mut ResourceOpenState| {
            let asked = policy.pending[0].clone();
            assert!(asked.prepare_request.is_some() && asked.selected.is_none());
            assert!(!asked.question.remember.offers_always());
            policy.handle_choice(
                41,
                FILE_EXPLORER_APPLICATION_ID,
                instance(),
                &choice(&asked, ChoiceOperation::Claim),
                false,
            );
            let action = policy.handle_choice(
                42,
                FILE_EXPLORER_APPLICATION_ID,
                instance(),
                &choice(
                    &asked,
                    ChoiceOperation::Select {
                        kind: ProgramKind::Entry,
                        program: asked.question.handlers[0].program.clone(),
                        persist: true,
                        activation_token: None,
                    },
                ),
                false,
            );
            let replies = match action {
                DesktopAction::Batch { actions } => actions,
                other => vec![other],
            };
            assert!(replies.iter().any(|action| matches!(
                action,
                DesktopAction::AnswerDesktopServiceRequest { request: 40, body }
                    if matches!(
                        serde_json::from_slice(body).unwrap(),
                        PortalReply::Selected { persist: false, .. }
                    )
            )));
            assert!(!policy.pending[0].persist);
            policy.validate().unwrap();
            asked.question.remember
        };

        // A program that runs unconfined asking: no default is used.
        let mut policy = ResourceOpenState::default();
        let action = prepare(&mut policy, &mut state, "program", file(false), None, false);
        assert!(!matches!(
            action,
            DesktopAction::AnswerDesktopServiceRequest { .. }
        ));
        assert_eq!(asked_without_always(&mut policy), wire::Remember::Never);

        // The session's opener asking for a file the person opened.
        let mut policy = ResourceOpenState::default();
        let action = prepare(&mut policy, &mut state, "opened", file(false), None, true);
        assert!(!matches!(
            action,
            DesktopAction::AnswerDesktopServiceRequest { .. }
        ));
        assert_eq!(asked_without_always(&mut policy), wire::Remember::ThisFile);

        let mut policy = ResourceOpenState::default();
        prepare(
            &mut policy,
            &mut state,
            "confined",
            file(false),
            Some("org.example.Sandboxed"),
            false,
        );
        assert_eq!(asked_without_always(&mut policy), wire::Remember::Never);

        // The per-file memory belongs to the session's opener alone, and
        // neither mark is ever given for a folder.
        for (resource, caller, remember_file) in [
            (file(false), Some("org.example.Sandboxed"), true),
            (file(true), None, false),
            (file(true), None, true),
        ] {
            let mut policy = ResourceOpenState::default();
            let action = prepare(
                &mut policy,
                &mut state,
                "refused",
                resource,
                caller,
                remember_file,
            );
            assert!(matches!(reply(action), PortalReply::Unavailable { .. }));
            assert!(!policy.active());
        }
    }
    #[test]
    fn implicit_file_fallback_is_not_a_resolved_portal_default() {
        let handler = pending().question.handlers.remove(0);
        assert!(!actual_default(&handler, None));
        assert!(!actual_default(&handler, Some("missing.desktop")));
        assert!(actual_default(&handler, Some("org.example.Viewer.desktop")));
    }

    #[test]
    fn repository_app_portal_default_and_launch_match_repository() {
        let mut photos_app = super::super::tests::catalog_app("viewer", 800, 600);
        photos_app.repository = Some("photos".to_owned());
        photos_app.open_path = true;
        photos_app.open_types = vec!["image/png".to_owned()];
        let _catalog = super::super::tests::hold_catalog(vec![photos_app]);

        let repo_handler = Handler {
            kind: ProgramKind::App,
            program: "viewer.photos".to_owned(),
            name: "photos · Viewer".to_owned(),
            detail: String::new(),
            claims: true,
            default: true,
            sandbox: None,
        };
        assert!(actual_default(
            &repo_handler,
            Some("seeddesk-viewer.photos.desktop")
        ));
        assert!(actual_default(
            &repo_handler,
            Some("seeddesk-viewer.desktop")
        ));
        assert!(!actual_default(
            &repo_handler,
            Some("seeddesk-viewer.studio.desktop")
        ));

        let state = super::super::tests::desk_state();
        let resource = Resource::File {
            path: b"/tmp/photo.png".to_vec(),
            directory: false,
        };
        let launched = launch_resource(&state, 7, &repo_handler, &resource, None, false).unwrap();
        assert!(matches!(
            launched,
            DesktopAction::LaunchApplication { application_id, .. } if application_id == "viewer"
        ));

        let other_handler = Handler {
            program: "viewer.studio".to_owned(),
            ..repo_handler
        };
        assert!(launch_resource(&state, 8, &other_handler, &resource, None, false).is_err());
    }
    #[test]
    fn lifecycle_observations_retire_only_bound_task_instances_and_exact_handles() {
        let mut p = pending();
        let mut policy = ResourceOpenState::default();
        assert!(!policy.active());
        assert_eq!(policy.next_wake(), None);
        policy.pending.push(p.clone());
        assert!(policy.active());
        assert_eq!(policy.next_wake(), Some(CLAIM_WAIT));
        assert!(policy.chooser_instances().is_empty());
        assert!(policy.contains_handle(p.instance, &p.handle));
        assert!(
            !policy.contains_handle(DesktopApplicationInstance::Launch { serial: 8 }, &p.handle)
        );
        assert!(!policy.contains_handle(p.instance, "/other"));
        p.window = Some(DesktopApplicationInstance::Launch { serial: 99 });
        p.wait_micros = 0;
        policy.pending[0] = p.clone();
        assert_eq!(policy.next_wake(), None);
        assert_eq!(
            policy.chooser_instances(),
            BTreeSet::from([p.window.unwrap()])
        );
        policy.advance(true, 0);
        assert!(!policy.active());
        assert!(policy.chooser_instances().is_empty());
    }
    #[test]
    fn prepare_refuses_a_handle_already_owned_by_another_portal_operation() {
        let p = pending();
        let mut state = super::super::tests::desk_state();
        update_generation_state(&mut state, |generation| {
            generation
                .portal_file_completions
                .push(PortalFileCompletion {
                    request_handle: p.handle.clone(),
                    application_id: p.application.clone(),
                    application_instance: p.instance,
                })
        });
        let body = portal(
            &p,
            PortalOperation::Prepare {
                resource: p.question.resource.clone(),
                mime_type: p.question.mime_type.clone(),
                default: None,
                ask: true,
                writable: false,
                reveal: false,
                activation_token: None,
                caller: None,
                runs_when_opened: false,
                remember_file: false,
            },
        );
        let mut policy = ResourceOpenState::default();
        let result = policy.handle_portal(
            &mut state,
            17,
            p.application.clone(),
            p.instance,
            p.origin.clone(),
            &body,
            false,
            |_, _, _, _, _, _, _| panic!("a handle collision cannot launch"),
        );
        assert!(matches!(reply(result), PortalReply::Unavailable { .. }));
        assert!(!policy.active());
    }
}
