//! The Print portal lives in the private-bus helper, independently of any app.
//! Only dialog state and revocable consent cross the desktop-generation wire.
use super::*;
use seeddesk_printing::{Client, Error, Options, Printer};
use std::{fs::File, time::Instant};

const TOKEN_LIFETIME: Duration = Duration::from_secs(120);
const PRINTER_DISCOVERY: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.print_discovery");
const MAX_DIALOG_PRINTERS: usize = 16;
#[derive(Default)]
pub struct State {
    pub client: Option<Client>,
    pub tokens: BTreeMap<u32, Prepared>,
    pub next_token: u32,
}
pub struct Prepared {
    pub owner: String,
    origin_pid: Option<u32>,
    handle: String,
    printer: Printer,
    options: Options,
    render: portal::PrintRenderOptions,
    title: String,
    expires: Instant,
}
pub struct PreparedSettings {
    printer: Printer,
    options: Options,
    render: portal::PrintRenderOptions,
    title: String,
}
pub enum PrintResult {
    Prepared(Box<PreparedSettings>),
    Submitted(u32),
    Refused(Refusal),
    Failed(Error),
}

impl PortalService {
    pub fn expire_print_tokens(&mut self, owner: Option<&str>) {
        let expired = self
            .printing
            .tokens
            .iter()
            .filter(|(_, v)| {
                owner.is_some_and(|o| o == v.owner)
                    || seeddesk_core::clock::behaviour() >= v.expires
            })
            .map(|(k, _)| *k)
            .collect::<Vec<_>>();
        for key in expired {
            if let Some(token) = self.printing.tokens.remove(&key) {
                self.cleanup.submit(
                    &self.policy,
                    PolicyCall::CancelRequest {
                        request_handle: token.handle,
                    },
                    token.origin_pid,
                );
            }
        }
    }

    pub fn print_response(
        &mut self,
        handle: &str,
        owner: &str,
        pid: Option<u32>,
        result: PrintResult,
    ) -> Message {
        let (code, values) = match result {
            PrintResult::Prepared(prepared) => {
                let PreparedSettings {
                    printer,
                    options,
                    render,
                    title,
                } = *prepared;
                self.expire_print_tokens(None);
                if self.printing.tokens.len() >= portal::MAX_PORTAL_REQUESTS
                    || self.printing.next_token == u32::MAX
                {
                    self.cleanup.submit(
                        &self.policy,
                        PolicyCall::CancelRequest {
                            request_handle: handle.into(),
                        },
                        pid,
                    );
                    return response_signal(handle, owner, RESPONSE_OTHER, empty_dictionary());
                }
                self.printing.next_token += 1;
                let token = self.printing.next_token;
                let settings = settings(&printer, &options, &render);
                let copies = options.copies;
                let page_setup = page_setup(&options, &render);
                self.printing.tokens.insert(
                    token,
                    Prepared {
                        owner: owner.into(),
                        origin_pid: pid,
                        handle: handle.into(),
                        printer,
                        options,
                        render,
                        title,
                        expires: seeddesk_core::clock::behaviour() + TOKEN_LIFETIME,
                    },
                );
                (
                    RESPONSE_SUCCESS,
                    dictionary(vec![
                        ("settings", settings),
                        ("page-setup", page_setup),
                        ("token", Value::Uint32(token)),
                        ("seeddesk-copies", Value::Uint32(copies)),
                    ]),
                )
            }
            PrintResult::Submitted(job) => (
                RESPONSE_SUCCESS,
                dictionary(vec![("seeddesk-job-id", Value::Uint32(job))]),
            ),
            PrintResult::Refused(reason) => (
                if matches!(reason, Refusal::Cancelled | Refusal::Locked) {
                    RESPONSE_CANCELLED
                } else {
                    RESPONSE_OTHER
                },
                empty_dictionary(),
            ),
            PrintResult::Failed(error) => (
                RESPONSE_OTHER,
                dictionary(vec![("seeddesk-error", Value::Str(error.to_string()))]),
            ),
        };
        response_signal(handle, owner, code, values)
    }

    pub fn handle_print(&mut self, call: &Message, pid: Option<u32>) -> Message {
        let prepare = match call.member.as_deref() {
            Some("PreparePrint") => true,
            Some("Print") => false,
            _ => return unknown_method(call),
        };
        if !has_signature(
            call,
            if prepare {
                "ssa{sv}a{sv}a{sv}"
            } else {
                "ssha{sv}"
            },
        ) {
            return invalid(call, "The print request has invalid arguments");
        }
        let Some(owner) = call.sender.clone() else {
            return invalid(call, "The session bus did not identify the caller");
        };
        let Some(pid) = pid.filter(|p| *p != 0) else {
            return not_allowed(call, "The print caller could not be identified");
        };
        let parent = call.body[0].as_str().unwrap_or_default();
        let title = call.body[1].as_str().unwrap_or_default();
        if parent.len() > 255
            || title.len() > 256
            || parent.chars().any(char::is_control)
            || title.chars().any(char::is_control)
            || (!parent.is_empty()
                && !parent.starts_with("wayland:")
                && !parent.starts_with("x11:"))
        {
            return invalid(call, "The print window or title is invalid");
        }
        let Some(opts) = exact_dictionary(call.body.get(if prepare { 4 } else { 3 })) else {
            return invalid(call, "Print options must be a dictionary");
        };
        let request_token = match option_token(opts, "handle_token") {
            Ok(v) => v,
            Err(()) => return invalid(call, "The print request handle is invalid"),
        };
        let modal = match option_bool(opts, "modal", true) {
            Ok(v) => v,
            Err(()) => return invalid(call, "The modal option must be a boolean"),
        };
        let token = match option_u32(opts, "token", 0) {
            Ok(v) => v,
            Err(()) => return invalid(call, "The preparation token must be an unsigned integer"),
        };
        let hints = if prepare {
            match parse_hints(&call.body[2], &call.body[3]) {
                Ok(v) => v,
                Err(()) => {
                    return invalid(
                        call,
                        "The print settings or page setup are invalid or unsupported",
                    )
                }
            }
        } else {
            Hints::default()
        };
        let document = if prepare {
            None
        } else {
            match call.body.get(2) {
                Some(Value::UnixFd(index)) => match call.unix_fd(*index) {
                    Ok(fd) => Some(File::from(fd)),
                    Err(_) => return invalid(call, "The document descriptor cannot be read"),
                },
                _ => return invalid(call, "Print requires a readable document descriptor"),
            }
        };
        self.expire_print_tokens(None);
        let request = handle_path(REQUEST_PREFIX, &owner, &request_token);
        if self.requests.len() >= portal::MAX_PORTAL_REQUESTS
            || !self.handles_available([request.as_str()])
        {
            return not_allowed(
                call,
                "This print request is already used or the request limit was reached",
            );
        }
        let Some(worker) = self.worker_permit() else {
            return not_allowed(
                call,
                "The portal is busy. Try again after its current requests finish",
            );
        };
        let Some(client) = self.printing.client.clone() else {
            return not_allowed(call, "Printing is unavailable");
        };
        let prepared = if token != 0 {
            if prepare
                || self
                    .printing
                    .tokens
                    .get(&token)
                    .is_none_or(|v| v.owner != owner || v.origin_pid != Some(pid))
            {
                return invalid(
                    call,
                    "The preparation token is expired, already used, or belongs to another caller",
                );
            }
            self.printing.tokens.remove(&token)
        } else {
            None
        };
        self.remember_handles([request.as_str()]);
        let cancelled = Arc::new(AtomicBool::new(false));
        self.requests.insert(
            request.clone(),
            PortalRequest {
                owner,
                origin_pid: Some(pid),
                kind: RequestKind::Print,
                cancelled: cancelled.clone(),
            },
        );
        let context = WorkerContext {
            policy: self.policy.clone(),
            answers: self.answers.clone(),
            request: request.clone(),
            origin_pid: Some(pid),
            cancelled,
            worker,
            cleanup: self.cleanup.clone(),
        };
        let parent = parent.to_owned();
        let title = title.to_owned();
        thread::spawn(move || {
            run(
                context,
                PrintWork {
                    prepared,
                    document,
                    parent,
                    title,
                    modal,
                    hints,
                    client,
                },
            )
        });
        Message::reply_to(call, vec![Value::ObjectPath(request)])
    }
}

struct PrintWork {
    prepared: Option<Prepared>,
    document: Option<File>,
    parent: String,
    title: String,
    modal: bool,
    hints: Hints,
    client: Client,
}
fn run(context: WorkerContext, work: PrintWork) {
    let PrintWork {
        prepared,
        document,
        parent,
        title,
        modal,
        hints,
        client,
    } = work;
    let mut consent_handle = context.request.clone();
    let mut approved_title = title;
    let work = || -> Result<PrintResult, PrintResult> {
        let bytes = document
            .as_ref()
            .map(|file| {
                seeddesk_printing::cache_directory("seeddesk-desktop/printing").and_then(|cache| {
                    seeddesk_printing::snapshot_document(file, &context.cancelled, &cache)
                })
            })
            .transpose()
            .map_err(PrintResult::Failed)?;
        let (printer, options, render) = if let Some(prepared) = prepared {
            consent_handle = prepared.handle;
            approved_title = prepared.title;
            (prepared.printer, prepared.options, prepared.render)
        } else {
            let mut snapshot = client.snapshot().map_err(PrintResult::Failed)?;
            // Keep the person's default eligible even in a large installation,
            // and count usable destinations rather than unsupported queues.
            snapshot
                .printers
                .sort_by_key(|p| Some(&p.name) != snapshot.default.as_ref());
            let discovery_started = PRINTER_DISCOVERY.now();
            let mut printers = Vec::new();
            for queue in snapshot.printers {
                if printers.len() == MAX_DIALOG_PRINTERS
                    || PRINTER_DISCOVERY.since(discovery_started) >= Duration::from_secs(10)
                {
                    break;
                }
                if context.cancelled.load(Ordering::Acquire) {
                    return Err(PrintResult::Refused(Refusal::Cancelled));
                }
                if let Ok(mut printer) = client.printer(&queue.name) {
                    printer
                        .media
                        .retain(|name| seeddesk_printing::media_size(name).is_some());
                    if !printer.media.contains(&printer.defaults.media) {
                        let Some(media) = printer.media.first() else {
                            continue;
                        };
                        printer.defaults.media = media.clone();
                    }
                    if printer.formats.iter().any(|f| f == "application/pdf") {
                        printer.formats = vec!["application/pdf".into()];
                        for (values, default) in [
                            (&mut printer.media, &mut printer.defaults.media),
                            (&mut printer.sides, &mut printer.defaults.sides),
                            (&mut printer.color, &mut printer.defaults.color),
                        ] {
                            if let Some(index) = values.iter().position(|v| v == default) {
                                values.swap(0, index);
                            }
                            values.truncate(32);
                        }
                        printers.push(printer);
                        if serde_json::to_vec(&printers).map_or(true, |b| b.len() > 48 * 1024) {
                            printers.pop();
                            break;
                        }
                    }
                }
            }
            if printers.is_empty() {
                return Err(PrintResult::Failed(Error::Unavailable));
            }
            let selected = printers
                .iter()
                .position(|p| Some(&p.name) == hints.printer.as_ref())
                .or_else(|| {
                    printers
                        .iter()
                        .position(|p| Some(&p.name) == snapshot.default.as_ref())
                })
                .unwrap_or(0);
            let mut options = printers[selected].defaults.clone();
            if (1..=printers[selected].max_copies).contains(&hints.options.copies) {
                options.copies = hints.options.copies;
            }
            for (chosen, hint, values) in [
                (
                    &mut options.media,
                    &hints.options.media,
                    &printers[selected].media,
                ),
                (
                    &mut options.sides,
                    &hints.options.sides,
                    &printers[selected].sides,
                ),
                (
                    &mut options.color,
                    &hints.options.color,
                    &printers[selected].color,
                ),
            ] {
                if values.contains(hint) {
                    *chosen = hint.clone();
                }
            }
            let reply = print_policy_call(
                &context,
                &PolicyCall::ChoosePrint {
                    request_handle: context.request.clone(),
                    request: Box::new(portal::PrintDialogRequest {
                        parent_window: parent.clone(),
                        title: approved_title.clone(),
                        modal,
                        printers,
                        selected,
                        options,
                        render: hints.render,
                        can_render: bytes.is_none(),
                    }),
                },
            )
            .map_err(|_| PrintResult::Refused(Refusal::Transport))?;
            match reply {
                PolicyReply::PrintChosen {
                    printer,
                    options,
                    render,
                } if printer.supports(&options)
                    && render.valid()
                    && (bytes.is_none() || render == portal::PrintRenderOptions::default()) =>
                {
                    (*printer, options, render)
                }
                PolicyReply::Refused { reason } => return Err(PrintResult::Refused(reason)),
                _ => return Err(PrintResult::Refused(Refusal::Transport)),
            }
        };
        if context.cancelled.load(Ordering::Acquire) {
            return Err(PrintResult::Refused(Refusal::Cancelled));
        }
        let Some(bytes) = bytes else {
            return Ok(PrintResult::Prepared(Box::new(PreparedSettings {
                printer,
                options,
                render,
                title: approved_title,
            })));
        };
        // Consume revocable consent exactly once, on the active generation.
        // Lock, caller death and cancellation withdraw this marker. A reload
        // carries it but never owns a document or a job-submission operation.
        match print_policy_call(
            &context,
            &PolicyCall::CompletePrint {
                request_handle: consent_handle.clone(),
                parent_window: parent.clone(),
            },
        ) {
            Ok(PolicyReply::Accepted) => {}
            Ok(PolicyReply::Refused { reason }) => return Err(PrintResult::Refused(reason)),
            _ => return Err(PrintResult::Refused(Refusal::Transport)),
        }
        let job = client
            .submit_snapshot(
                &printer,
                &options,
                &bytes.with_title(&approved_title),
                &context.cancelled,
            )
            .map_err(PrintResult::Failed)?;
        // The scheduler has accepted real work. Follow it independently of
        // Request.Close, caller death or the revocable consent just consumed.
        // This bounded metadata call never submits or changes the print result.
        let _ = policy_call(
            &context.policy,
            &PolicyCall::RegisterAcceptedPrintJob {
                destination: printer.name.clone(),
                id: job,
            },
            None,
            None,
        );
        Ok(PrintResult::Submitted(job))
    };
    let outcome = match work() {
        Ok(result) | Err(result) => result,
    };
    if !matches!(outcome, PrintResult::Prepared(..)) || context.cancelled.load(Ordering::Acquire) {
        context.cleanup.submit(
            &context.policy,
            PolicyCall::CancelRequest {
                request_handle: consent_handle,
            },
            context.origin_pid,
        );
    }
    let _ = context.answers.send(WorkerAnswer {
        request: context.request,
        outcome: WorkerOutcome::Print(outcome),
        _worker: context.worker,
    });
}

#[derive(Default)]
struct Hints {
    options: Options,
    render: portal::PrintRenderOptions,
    printer: Option<String>,
}

fn parse_hints(settings: &Value, page: &Value) -> Result<Hints, ()> {
    let Some(settings) = exact_dictionary(Some(settings)) else {
        return Err(());
    };
    let Some(page) = exact_dictionary(Some(page)) else {
        return Err(());
    };
    let entries = settings.as_array().ok_or(())?;
    if entries.len() > 64 {
        return Err(());
    }
    for entry in entries {
        let Value::DictEntry(_, value) = entry else {
            return Err(());
        };
        let Value::Variant(value) = value.as_ref() else {
            return Err(());
        };
        if !matches!(value.as_ref(),Value::Str(s) if s.len()<=1024&&!s.chars().any(char::is_control))
        {
            return Err(());
        }
    }
    let entries = page.as_array().ok_or(())?;
    if entries.len() > 16 {
        return Err(());
    }
    for entry in entries {
        let Value::DictEntry(_, value) = entry else {
            return Err(());
        };
        let Value::Variant(value) = value.as_ref() else {
            return Err(());
        };
        match value.as_ref() {
            Value::Str(s) if s.len() <= 256 => {}
            Value::Double(n) if n.is_finite() && (0.0..=2000.0).contains(n) => {}
            _ => return Err(()),
        }
    }
    let string = |key| settings.entry(key).and_then(Value::as_str).unwrap_or("");
    let orientation = page
        .entry("Orientation")
        .and_then(Value::as_str)
        .unwrap_or_else(|| string("orientation"));
    let landscape = match orientation {
        "" | "portrait" => false,
        "landscape" => true,
        _ => return Err(()),
    };
    let pages = match string("print-pages") {
        "" | "all" => seeddesk_printing::PageSelection::All,
        "ranges" => portal_ranges(string("page-ranges"))?,
        _ => return Err(()),
    };
    let render = portal::PrintRenderOptions { landscape, pages };
    if !render.valid() {
        return Err(());
    }
    Ok(Hints {
        render,
        printer: (!string("printer").is_empty()).then(|| string("printer").to_owned()),
        options: Options {
            copies: string("n-copies").parse().unwrap_or(0),
            media: if string("paper-format").is_empty() {
                page.entry("Name").and_then(Value::as_str).unwrap_or("")
            } else {
                string("paper-format")
            }
            .into(),
            sides: match string("duplex") {
                "vertical" => "two-sided-long-edge",
                "horizontal" => "two-sided-short-edge",
                "simplex" => "one-sided",
                _ => "",
            }
            .into(),
            color: match string("use-color") {
                "true" => "color",
                "false" => "monochrome",
                _ => "",
            }
            .into(),
        },
    })
}

// Public portal page ranges are 0-based; shift to 1-based inclusive before calling the shared
// parser.
fn portal_ranges(text: &str) -> Result<seeddesk_printing::PageSelection, ()> {
    if text.trim().is_empty() {
        return Err(());
    }
    let mut human = String::new();
    for part in text.split_inclusive([',', '-']) {
        let delimiter = part.chars().last().filter(|c| matches!(c, ',' | '-'));
        let number = if delimiter.is_some() {
            &part[..part.len() - 1]
        } else {
            part
        };
        let number = number
            .trim()
            .parse::<usize>()
            .map_err(|_| ())?
            .checked_add(1)
            .ok_or(())?;
        human.push_str(&number.to_string());
        if let Some(delimiter) = delimiter {
            human.push(delimiter);
        }
    }
    seeddesk_printing::PageSelection::parse(&human).map_err(|_| ())
}

fn settings(printer: &Printer, options: &Options, render: &portal::PrintRenderOptions) -> Value {
    let mut values = vec![
        ("printer", Value::Str(printer.name.clone())),
        // Render one document. GTK's file backend expands n-copies into PDF
        // pages; the spooler applies the approved count retained by the token.
        ("n-copies", Value::Str("1".into())),
        ("paper-format", Value::Str(options.media.clone())),
        (
            "duplex",
            Value::Str(
                match options.sides.as_str() {
                    "two-sided-long-edge" => "vertical",
                    "two-sided-short-edge" => "horizontal",
                    _ => "simplex",
                }
                .into(),
            ),
        ),
        (
            "use-color",
            Value::Str((!matches!(options.color.as_str(), "monochrome" | "bi-level")).to_string()),
        ),
        (
            "orientation",
            Value::Str(
                if render.landscape {
                    "landscape"
                } else {
                    "portrait"
                }
                .into(),
            ),
        ),
        (
            "print-pages",
            Value::Str(
                if matches!(render.pages, seeddesk_printing::PageSelection::All) {
                    "all"
                } else {
                    "ranges"
                }
                .into(),
            ),
        ),
        ("page-set", Value::Str("all".into())),
        ("scale", Value::Str("100".into())),
        ("number-up", Value::Str("1".into())),
        ("reverse", Value::Str("false".into())),
    ];
    if !matches!(render.pages, seeddesk_printing::PageSelection::All) {
        values.push(("page-ranges", Value::Str(render.portal_ranges())));
    }
    dictionary(values)
}
fn page_setup(options: &Options, render: &portal::PrintRenderOptions) -> Value {
    let (width, height) = seeddesk_printing::media_size(&options.media)
        .expect("the dialog offers only dimensioned PWG media");
    dictionary(vec![
        ("Name", Value::Str(options.media.clone())),
        ("DisplayName", Value::Str(options.media.clone())),
        ("Width", Value::Double(width)),
        ("Height", Value::Double(height)),
        ("MarginTop", Value::Double(6.35)),
        ("MarginBottom", Value::Double(6.35)),
        ("MarginLeft", Value::Double(6.35)),
        ("MarginRight", Value::Double(6.35)),
        (
            "Orientation",
            Value::Str(
                if render.landscape {
                    "landscape"
                } else {
                    "portrait"
                }
                .into(),
            ),
        ),
    ])
}

#[cfg(test)]
#[path = "portal_print_tests.rs"]
mod tests;

fn print_policy_call(context: &WorkerContext, call: &PolicyCall) -> Result<PolicyReply> {
    let body = portal::encode_policy_call(call.clone())?;
    let answer = desktop_service::call_cancellable(
        context.policy.path(),
        &body,
        None,
        context.origin_pid,
        portal::PORTAL_POLICY_TIMEOUT,
        &context.cancelled,
    )?;
    portal::decode_policy_reply(&answer)
}
