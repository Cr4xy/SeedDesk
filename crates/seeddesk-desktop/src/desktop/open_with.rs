use super::*;

// Ranks Open with... candidates (default, type match, ancestor match, file-capable, other;
// alphabetical within rank). Default lookup is a subprocess run by File Explorer on its own thread
// because this worker must not spawn one inside a bounded input exchange.

const SCHEME_ASSOCIATION_PREFIX: &str = "x-scheme-handler/";

pub(super) const OPEN_WITH_SERVICE_VERSION: u32 = 1;
/// How long a program's name or line of detail may be in the answer. A real
/// entry's name is a word or two; the bound keeps one strange entry from
/// crowding the rest of the list out of a packet.
pub(super) const MAX_OPEN_WITH_TEXT_CHARS: usize = 96;
/// The longest program identity a request may name: a desktop-file identity
/// is bounded by the entry specification at 255 bytes, and a repository app's
/// is far shorter.
pub(super) const MAX_OPEN_WITH_PROGRAM_BYTES: usize = 255;
/// The most an answer may serialize to. This stays below the service packet
/// bound by more than a header, so an answer that fits here fits on the wire.
const MAX_OPEN_WITH_REPLY_BYTES: usize =
    seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES - 1024;

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum OpenWithServiceRequest {
    /// Every program that could open this file, ranked. `default` names the
    /// desktop-file identity the machine's association table would open it
    /// with today, when File Explorer found one.
    List {
        service: String,
        version: u32,
        /// The file this is about, absolute. Empty for a link.
        #[serde(default)]
        path: Vec<u8>,
        #[serde(default)]
        uri: Option<Vec<u8>>,
        mime_type: String,
        #[serde(default)]
        default: Option<String>,
    },
    Open {
        service: String,
        version: u32,
        #[serde(default)]
        path: Vec<u8>,
        #[serde(default)]
        uri: Option<Vec<u8>>,
        mime_type: String,
        kind: OpenWithProgramKind,
        program: String,
    },
}

/// Keeps file byte paths and URIs separate throughout so a sender-encoded URI reaches the launched
/// program unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OpenWithResource<'a> {
    File(&'a [u8]),
    Link(&'a [u8]),
}

pub(super) const MAX_OPEN_WITH_URI_BYTES: usize = 2048;

/// Accepts any bounded byte string starting with a scheme and free of control bytes. Bytes after
/// the scheme (spaces, shell metacharacters, queries) are unchecked because launches quote
/// arguments byte-for-byte.
pub(super) fn valid_open_with_uri(uri: &[u8]) -> bool {
    if uri.is_empty() || uri.len() > MAX_OPEN_WITH_URI_BYTES {
        return false;
    }
    if uri.iter().any(|byte| *byte < 0x20 || *byte == 0x7f) {
        return false;
    }
    let Some(colon) = uri.iter().position(|byte| *byte == b':') else {
        return false;
    };
    let scheme = &uri[..colon];
    !scheme.is_empty()
        && scheme[0].is_ascii_alphabetic()
        && scheme
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}

/// The one thing a request is about, or nothing when it names both or
/// neither.
pub(super) fn open_with_resource<'a>(
    path: &'a [u8],
    uri: Option<&'a Vec<u8>>,
) -> Option<OpenWithResource<'a>> {
    match (path.is_empty(), uri) {
        (true, Some(uri)) if valid_open_with_uri(uri) => Some(OpenWithResource::Link(uri)),
        (false, None) if valid_absolute_launch_path(path) => Some(OpenWithResource::File(path)),
        _ => None,
    }
}

/// Identifies which table a listed program came from and how it is launched: repository app by
/// catalog identity, installed program by desktop-file identity, or this generation's app by
/// registry identity.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum OpenWithProgramKind {
    App,
    Entry,
    Desktop,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct OpenWithProgram {
    pub(super) kind: OpenWithProgramKind,
    pub(super) program: String,
    pub(super) name: String,
    pub(super) detail: String,
    /// Whether the program says it opens this kind of file.
    pub(super) claims: bool,
    /// Whether the program can be handed a file at all. One that cannot is
    /// still listed and still started; it just opens on its own.
    pub(super) takes_file: bool,
    pub(super) default: bool,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum OpenWithServiceReply {
    Programs {
        version: u32,
        programs: Vec<OpenWithProgram>,
        /// How many of the lowest-ranked programs did not fit in the packet.
        omitted: usize,
    },
    Opened {
        version: u32,
        application: String,
        /// Whether the program was handed the file. False for a program with
        /// no place for one, which was started on its own instead.
        took_file: bool,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

pub(super) fn open_with_reply(request: u64, reply: OpenWithServiceReply) -> DesktopAction {
    json_service_reply(request, reply)
}

pub(super) fn open_with_unavailable(request: u64, reason: impl Into<String>) -> DesktopAction {
    open_with_reply(
        request,
        OpenWithServiceReply::Unavailable {
            version: OPEN_WITH_SERVICE_VERSION,
            reason: reason.into(),
        },
    )
}

const INVALID_OPEN_WITH_REQUEST: &str =
    "File Explorer sent an invalid request to open the file with a program. Close and reopen File Explorer, then try again.";

pub(super) use seeddesk_desktop_applications::resource_open::valid_mime_type;

/// Whether one program identity is a thing this desktop will look up: a
/// desktop-file identity, a catalog identity, or a registry identity, all of
/// which are short and made of the characters an entry name allows.
pub(super) fn valid_open_with_program(program: &str) -> bool {
    !program.is_empty()
        && program.len() <= MAX_OPEN_WITH_PROGRAM_BYTES
        && program
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// The association identity a repository app is recorded under.
pub(super) fn seeddesk_association_id(application_id: &str) -> String {
    format!("{SEEDDESK_ASSOCIATION_PREFIX}{application_id}{SEEDDESK_ASSOCIATION_SUFFIX}")
}

/// The program identity a catalog app is offered and recorded under: its bare
/// id for SeedDesk's own apps, or `<id>.<repository>` for an app of an Asset
/// Repository.
pub(super) fn app_program_identity(application: &CatalogApplication) -> String {
    match application.repository.as_deref() {
        Some(repository) => format!("{}.{repository}", application.id),
        None => application.id.clone(),
    }
}

/// The catalog app `program` names: a bare `<id>` matches whichever app holds
/// that id, while `<id>.<repository>` matches only an app of that repository.
pub(super) fn app_for_program<'a>(
    applications: &'a [CatalogApplication],
    program: &str,
) -> Option<&'a CatalogApplication> {
    applications.iter().find(|application| {
        application.id == program || app_program_identity(application) == program
    })
}

pub(super) fn handle_open_with_service_request(
    state: &mut DesktopState,
    request: u64,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    let Ok(call) = serde_json::from_slice::<OpenWithServiceRequest>(&body) else {
        return open_with_unavailable(request, INVALID_OPEN_WITH_REQUEST);
    };
    if descriptor {
        return open_with_unavailable(request, INVALID_OPEN_WITH_REQUEST);
    }
    match call {
        OpenWithServiceRequest::List {
            service,
            version,
            path,
            uri,
            mime_type,
            default,
        } => {
            let Some(resource) = open_with_resource(&path, uri.as_ref()) else {
                return open_with_unavailable(request, INVALID_OPEN_WITH_REQUEST);
            };
            if service != "open_with"
                || version != OPEN_WITH_SERVICE_VERSION
                || !valid_mime_type(&mime_type)
                || default
                    .as_deref()
                    .is_some_and(|default| !valid_open_with_program(default))
            {
                return open_with_unavailable(request, INVALID_OPEN_WITH_REQUEST);
            }
            // Only a file has a name for the one repository app whose format
            // is recognised by extension; a link has none to consult.
            let named = match resource {
                OpenWithResource::File(path) => path,
                OpenWithResource::Link(_) => b"",
            };
            let programs = open_with_programs(named, &mime_type, default.as_deref());
            let (programs, omitted) = bounded_programs(programs);
            open_with_reply(
                request,
                OpenWithServiceReply::Programs {
                    version: OPEN_WITH_SERVICE_VERSION,
                    programs,
                    omitted,
                },
            )
        }
        OpenWithServiceRequest::Open {
            service,
            version,
            path,
            uri,
            mime_type,
            kind,
            program,
        } => {
            let Some(resource) = open_with_resource(&path, uri.as_ref()) else {
                return open_with_unavailable(request, INVALID_OPEN_WITH_REQUEST);
            };
            if service != "open_with"
                || version != OPEN_WITH_SERVICE_VERSION
                || !valid_mime_type(&mime_type)
                || !valid_open_with_program(&program)
            {
                return open_with_unavailable(request, INVALID_OPEN_WITH_REQUEST);
            }
            open_with_program(state, request, resource, kind, &program)
        }
    }
}

pub(super) fn open_with_programs(
    path: &[u8],
    mime_type: &str,
    default: Option<&str>,
) -> Vec<OpenWithProgram> {
    let mime_type = mime_type.to_ascii_lowercase();
    let ancestors = program::mime_ancestors(&mime_type);
    let mut wanted = vec![mime_type.clone()];
    wanted.extend(ancestors.iter().cloned());
    let own = own_menu_applications()
        .map(|(application, detail)| OwnProgram {
            application_id: application.application_id,
            label: application.label,
            detail,
        })
        .collect::<Vec<_>>();
    let catalog = catalog_applications();
    let entries = program::applications();
    let unlisted = program::unlisted_handlers(&wanted);
    let links = mime_type.starts_with(SCHEME_ASSOCIATION_PREFIX);
    rank_programs(&RankInputs {
        own: &own,
        catalog: &catalog,
        entries: &entries,
        unlisted: &unlisted,
        mime_type: &mime_type,
        ancestors: &ancestors,
        fallback: seeddesk_file_fallback(&catalog, &mime_type, path)
            .map(|application| application.id.as_str()),
        default,
        links,
    })
}

/// Reads installed catalog only; association IO belongs on caller workers.
pub(super) fn programs_for_type(mime_type: &str, default: Option<&str>) -> Vec<OpenWithProgram> {
    let links = mime_type
        .to_ascii_lowercase()
        .starts_with(SCHEME_ASSOCIATION_PREFIX);
    ranked_programs_for_type(mime_type, default)
        .into_iter()
        .filter(|row| !links || row.kind == OpenWithProgramKind::Entry && row.takes_file)
        .collect()
}

/// Keep unsupported rows available only for explaining a recorded default.
pub(super) fn ranked_programs_for_type(
    mime_type: &str,
    default: Option<&str>,
) -> Vec<OpenWithProgram> {
    program::poll_handler_catalog();
    let mime_type = mime_type.to_ascii_lowercase();
    let ancestors = program::cached_mime_ancestors(&mime_type);
    let mut wanted = vec![mime_type.clone()];
    wanted.extend(ancestors.iter().cloned());
    let catalog = catalog_applications();
    let entries = program::cached_handlers_for(&wanted, default).unwrap_or_default();
    rank_programs(&RankInputs {
        own: &[],
        catalog: &catalog,
        entries: &entries,
        unlisted: &[],
        mime_type: &mime_type,
        ancestors: &ancestors,
        fallback: seeddesk_core::desktop_protocol::repository_app_for_file(
            &catalog, &mime_type, None,
        )
        .map(|application| application.id.as_str()),
        default,
        links: mime_type.starts_with(SCHEME_ASSOCIATION_PREFIX),
    })
    .into_iter()
    .map(|mut row| {
        if row.kind == OpenWithProgramKind::App {
            row.claims = app_for_program(&catalog, &row.program)
                .is_some_and(|app| app.file_claim(&mime_type, None).is_some());
        }
        row
    })
    .collect()
}

pub(super) struct OwnProgram {
    pub(super) application_id: &'static str,
    pub(super) label: &'static str,
    pub(super) detail: &'static str,
}

/// Everything the ranking is decided from, gathered by the caller so the
/// decision itself reads no table and can be tried on made-up ones.
pub(super) struct RankInputs<'a> {
    pub(super) own: &'a [OwnProgram],
    pub(super) catalog: &'a [CatalogApplication],
    pub(super) entries: &'a [program::Application],
    pub(super) unlisted: &'a [program::Application],
    /// Lowercased.
    pub(super) mime_type: &'a str,
    /// Nearest first, lowercased.
    pub(super) ancestors: &'a [String],
    /// The repository app the desktop itself would fall back to for this
    /// file when the machine names no handler.
    pub(super) fallback: Option<&'a str>,
    /// The desktop-file identity the machine's association table names.
    pub(super) default: Option<&'a str>,
    /// Whether this is a link rather than a file, which changes what "can be
    /// handed one" means: an entry whose command line asks for `%f` asks for
    /// a path on this machine, and a link is not one.
    pub(super) links: bool,
}

const RANK_DEFAULT: u8 = 0;
const RANK_CLAIMS: u8 = 1;
const RANK_CLAIMS_ANCESTOR: u8 = 2;
const RANK_TAKES_FILE: u8 = 3;
const RANK_NO_FILE: u8 = 4;

pub(super) fn rank_programs(inputs: &RankInputs<'_>) -> Vec<OpenWithProgram> {
    let mut ranked: Vec<(u8, OpenWithProgram)> = Vec::new();
    let mut found_default = false;
    for own in inputs.own {
        ranked.push((
            RANK_NO_FILE,
            OpenWithProgram {
                kind: OpenWithProgramKind::Desktop,
                program: own.application_id.to_owned(),
                name: own.label.to_owned(),
                detail: own.detail.to_owned(),
                claims: false,
                takes_file: false,
                default: false,
            },
        ));
    }
    for application in inputs.catalog {
        if application.noninteractive || application.unlisted {
            continue;
        }
        let identity = app_program_identity(application);
        let claims = inputs.fallback == Some(application.id.as_str());
        let association = seeddesk_association_id(&identity);
        let default = inputs.default.is_some_and(|recorded| {
            seeddesk_core::associations::same_program(recorded, &association)
        });
        found_default |= default;
        // A repository app opens a file on this machine. None of them takes a
        // link, so a link is a thing they can be started beside rather than
        // handed.
        let takes = application.open_path && !inputs.links;
        let rank = if default {
            RANK_DEFAULT
        } else if claims {
            RANK_CLAIMS
        } else if takes {
            RANK_TAKES_FILE
        } else {
            RANK_NO_FILE
        };
        // Prefixes repository apps with `{repository} · ` so origin stays visible when long names
        // are truncated from the end.
        let title = catalog_title(application);
        let name = match application.repository.as_deref() {
            Some(repository) => format!("{repository} · {title}"),
            None => title,
        };
        ranked.push((
            rank,
            OpenWithProgram {
                kind: OpenWithProgramKind::App,
                program: identity,
                name,
                detail: catalog_description(application),
                claims,
                takes_file: takes,
                default,
            },
        ));
    }
    let mut seen_entries: Vec<&str> = Vec::new();
    for entry in inputs.entries.iter().chain(inputs.unlisted.iter()) {
        if entry.desktop_id.is_empty() || seen_entries.contains(&entry.desktop_id.as_str()) {
            continue;
        }
        seen_entries.push(&entry.desktop_id);
        let claims_exact = entry
            .mime_types
            .iter()
            .any(|claimed| claimed == inputs.mime_type);
        let claims_ancestor = entry
            .mime_types
            .iter()
            .any(|claimed| inputs.ancestors.iter().any(|ancestor| ancestor == claimed));
        // Compare via launch_key: association files store Desktop File IDs while rows store
        // activation IDs.
        let default = inputs.default.is_some_and(|wanted| {
            program::launch_key(wanted) == program::launch_key(&entry.desktop_id)
        });
        found_default |= default;
        let takes = if inputs.links {
            entry.dbus_name.is_some() || program::exec_takes_uri(&entry.exec)
        } else {
            entry.takes_file
        };
        let rank = if default {
            RANK_DEFAULT
        } else if claims_exact {
            RANK_CLAIMS
        } else if claims_ancestor {
            RANK_CLAIMS_ANCESTOR
        } else if takes {
            RANK_TAKES_FILE
        } else {
            RANK_NO_FILE
        };
        ranked.push((
            rank,
            OpenWithProgram {
                kind: OpenWithProgramKind::Entry,
                program: entry.desktop_id.clone(),
                name: entry.name.clone(),
                detail: entry.detail.clone(),
                claims: claims_exact || claims_ancestor,
                takes_file: takes,
                default,
            },
        ));
    }
    // A machine that names no handler opens the file with the desktop's own
    // fallback, so that is what the file opens with today. A link has no such
    // fallback: no repository app opens one.
    if !found_default && !inputs.links {
        if let Some(fallback) = inputs.fallback {
            let fallback_identity = inputs
                .catalog
                .iter()
                .find(|application| application.id == fallback)
                .map(app_program_identity);
            let wanted = fallback_identity.as_deref().unwrap_or(fallback);
            if let Some((rank, program)) = ranked.iter_mut().find(|(_, program)| {
                program.kind == OpenWithProgramKind::App
                    && program.program == wanted
                    && program.takes_file
            }) {
                *rank = RANK_DEFAULT;
                program.default = true;
            }
        }
    }
    ranked.sort_by(|(left_rank, left), (right_rank, right)| {
        left_rank
            .cmp(right_rank)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
            .then_with(|| left.program.cmp(&right.program))
    });
    ranked.into_iter().map(|(_, program)| program).collect()
}

fn clipped(text: &str) -> String {
    text.chars().take(MAX_OPEN_WITH_TEXT_CHARS).collect()
}

/// The list cut to what one answer packet holds, lowest-ranked programs
/// first to go, with a count of how many went.
pub(super) fn bounded_programs(programs: Vec<OpenWithProgram>) -> (Vec<OpenWithProgram>, usize) {
    let mut programs = programs
        .into_iter()
        .map(|mut program| {
            program.name = clipped(&program.name);
            program.detail = clipped(&program.detail);
            program
        })
        .collect::<Vec<_>>();
    let mut omitted = 0;
    loop {
        let reply = OpenWithServiceReply::Programs {
            version: OPEN_WITH_SERVICE_VERSION,
            programs,
            omitted,
        };
        let encoded = serde_json::to_vec(&reply).expect("serialize bounded open-with reply");
        let OpenWithServiceReply::Programs { programs: kept, .. } = reply else {
            unreachable!("the reply was built as a program list");
        };
        programs = kept;
        if encoded.len() <= MAX_OPEN_WITH_REPLY_BYTES || programs.is_empty() {
            return (programs, omitted);
        }
        // Drop a share of the tail at once: the loop re-encodes the whole
        // list each round, and a list far over the bound would otherwise pay
        // for every program it sheds.
        let excess = encoded.len() - MAX_OPEN_WITH_REPLY_BYTES;
        let average = encoded.len() / programs.len().max(1);
        let drop = (excess / average.max(1)).max(1).min(programs.len());
        programs.truncate(programs.len() - drop);
        omitted += drop;
    }
}

pub(super) fn output_under_pointer(state: &DesktopState) -> Option<ShellOutput> {
    sized_outputs(state)
        .into_iter()
        .find(|output| output.rectangle.contains(state.pointer))
}

fn open_with_program(
    state: &mut DesktopState,
    request: u64,
    resource: OpenWithResource<'_>,
    kind: OpenWithProgramKind,
    program: &str,
) -> DesktopAction {
    match kind {
        OpenWithProgramKind::App => {
            // A repository app is started with a file on this machine. A link
            // is not one, and handing it a URI as if it were a path is how a
            // program comes up on a file that does not exist.
            let OpenWithResource::File(path) = resource else {
                return open_with_unavailable(
                    request,
                    "SeedDesk's own apps open files rather than links. Choose an installed program for this kind of link.",
                );
            };
            let applications = catalog_applications();
            let Some(application) = app_for_program(&applications, program) else {
                return open_with_unavailable(
                    request,
                    "That SeedDesk app is no longer available. Choose another program for this file.",
                );
            };
            let mut parameters = BTreeMap::new();
            if application.open_path {
                parameters.insert(REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(), path.to_vec());
            }
            let spec = repository_program_spec(application);
            if validate_launch_parameters(&spec, &parameters).is_err() {
                return open_with_unavailable(
                    request,
                    format!(
                        "SeedDesk could not pass this file to {}. Move it to a shorter path, then try again.",
                        application.title
                    ),
                );
            }
            if application.open_path {
                if let Some(delivery) =
                    activation::open_in_existing_application(state, &application.id, path)
                {
                    return desktop_actions([
                        delivery,
                        open_with_reply(
                            request,
                            OpenWithServiceReply::Opened {
                                version: OPEN_WITH_SERVICE_VERSION,
                                application: application.title.clone(),
                                took_file: true,
                            },
                        ),
                    ]);
                }
            }
            let Some(rectangle) = application_placement(
                state.pointer,
                &sized_outputs(state),
                application.width,
                application.height,
            ) else {
                return open_with_unavailable(
                    request,
                    format!(
                        "SeedDesk could not place {} because no display is available. Reconnect a display, then try again.",
                        application.title
                    ),
                );
            };
            desktop_actions([
                launch_application_from_service(
                    &application.id,
                    rectangle,
                    LaunchSize::Desktop,
                    parameters,
                    request,
                ),
                open_with_reply(
                    request,
                    OpenWithServiceReply::Opened {
                        version: OPEN_WITH_SERVICE_VERSION,
                        application: application.title.clone(),
                        took_file: application.open_path,
                    },
                ),
            ])
        }
        OpenWithProgramKind::Desktop => {
            let Some((application, _)) = own_menu_applications()
                .find(|(application, _)| application.application_id == program)
            else {
                return open_with_unavailable(
                    request,
                    "That SeedDesk application is not available here. Choose another program for this file.",
                );
            };
            let Some(rectangle) = application_placement(
                state.pointer,
                &sized_outputs(state),
                application.width,
                application.height,
            ) else {
                return open_with_unavailable(
                    request,
                    format!(
                        "SeedDesk could not place {} because no display is available. Reconnect a display, then try again.",
                        application.label
                    ),
                );
            };
            let launch = launch_registered_application_from_service(
                application.application_id,
                rectangle,
                request,
            );
            if matches!(launch, DesktopAction::None) {
                return open_with_unavailable(
                    request,
                    format!(
                        "SeedDesk could not start {}. Choose another program for this file.",
                        application.label
                    ),
                );
            }
            desktop_actions([
                launch,
                open_with_reply(
                    request,
                    OpenWithServiceReply::Opened {
                        version: OPEN_WITH_SERVICE_VERSION,
                        application: application.label.to_owned(),
                        took_file: false,
                    },
                ),
            ])
        }
        OpenWithProgramKind::Entry => {
            let Some(application) = program::entry_launch(program) else {
                return open_with_unavailable(
                    request,
                    "That program is no longer installed on this machine. Choose another program for this file.",
                );
            };
            let Some(output) = output_under_pointer(state) else {
                return open_with_unavailable(
                    request,
                    format!(
                        "SeedDesk could not place {} because no display is available. Reconnect a display, then try again.",
                        application.name
                    ),
                );
            };
            let Some((launch, took_file)) =
                entry_launch_action(&application, resource, output, request)
            else {
                return open_with_unavailable(
                    request,
                    format!(
                        "SeedDesk could not start {} with this {}. Its command line could not be built, or what it opens is too long to pass whole.",
                        application.name,
                        match resource {
                            OpenWithResource::File(_) => "file",
                            OpenWithResource::Link(_) => "link",
                        }
                    ),
                );
            };
            desktop_actions([
                launch,
                open_with_reply(
                    request,
                    OpenWithServiceReply::Opened {
                        version: OPEN_WITH_SERVICE_VERSION,
                        application: application.name.clone(),
                        took_file,
                    },
                ),
            ])
        }
    }
}

/// Builds the broker launch action for an installed entry: D-Bus-activatable entries take a URI via
/// `Open`; `Exec` entries substitute field codes (links fill only URI codes, never `%f` path codes)
/// or launch standalone if none match.
pub(super) fn entry_launch_action(
    application: &program::Application,
    resource: OpenWithResource<'_>,
    output: ShellOutput,
    request: u64,
) -> Option<(DesktopAction, bool)> {
    let source = LaunchActivationSource::DesktopServiceRequest { request };
    if let Some(dbus_name) = application.dbus_name.as_deref() {
        let uri = match resource {
            OpenWithResource::File(path) => program::file_uri(path),
            // A link is already a URI, and re-encoding one is how a query
            // string loses its `&`. It travels as it arrived.
            OpenWithResource::Link(uri) => String::from_utf8(uri.to_vec()).ok()?,
        };
        let launch = launch_desktop_dbus_with_source(dbus_name, None, Some(&uri), output, source);
        return (!matches!(launch, DesktopAction::None)).then_some((launch, true));
    }
    let (arguments, filled) = match resource {
        OpenWithResource::File(path) => {
            program::exec_arguments_for_file(&application.exec, application.exec_context(), path)
        }
        OpenWithResource::Link(uri) => {
            program::exec_arguments_for_uri(&application.exec, application.exec_context(), uri)
        }
    };
    if arguments.is_empty() {
        return None;
    }
    let launch = launch_desktop_command_with_source(
        &arguments,
        application.terminal,
        Some(&application.desktop_id),
        application.directory.as_deref(),
        output,
        source,
    );
    (!matches!(launch, DesktopAction::None)).then_some((launch, filled))
}
