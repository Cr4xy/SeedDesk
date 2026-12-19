//! Read-only default application catalog; all preference IO is worker-only.
use super::*;

// App and desktop workers share the neutral association implementation.
pub(crate) use seeddesk_core::associations;

pub(super) const SERVICE: &str = "default_applications";
const VERSION: u32 = 1;
const MAX_TYPES: usize = 4096;
const REPLY_BYTES: usize =
    seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES - 1024;

#[derive(Debug, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Types {
        service: String,
        version: u32,
    },
    ListType {
        service: String,
        version: u32,
        mime_type: String,
        #[serde(default)]
        default: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum DefaultStatus {
    Available,
    Missing,
    Unsupported,
}

#[derive(Debug, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum Reply {
    Types {
        version: u32,
        types: Vec<String>,
        omitted: usize,
    },
    Programs {
        version: u32,
        programs: Vec<OpenWithProgram>,
        omitted: usize,
        default_status: Option<DefaultStatus>,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

/// This handler has no launch or mutation operation. Parent dispatch authorizes
/// only Settings before calling it; no application-provided identity is trusted.
pub(super) fn handle_service_request(request: u64, body: &[u8], descriptor: bool) -> DesktopAction {
    let call = serde_json::from_slice::<Request>(body);
    let refusal = || Reply::Unavailable {
        version: VERSION,
        reason: "The default application list could not be read. Refresh the list and try again."
            .to_owned(),
    };
    let reply = if descriptor {
        refusal()
    } else {
        match call {
            Ok(Request::Types { service, version }) if service == SERVICE && version == VERSION => {
                match program::handler_types() {
                    Some(mut types) => {
                        for app in catalog_applications()
                            .iter()
                            .filter(|app| app.open_path && !app.unlisted && !app.noninteractive)
                        {
                            types.extend(
                                app.open_types
                                    .iter()
                                    .filter(|kind| !kind.contains('*'))
                                    .cloned(),
                            );
                        }
                        types.retain(|kind| associations::valid_mime_type(kind));
                        types.sort_unstable();
                        types.dedup();
                        let mut omitted = types.len().saturating_sub(MAX_TYPES);
                        types.truncate(MAX_TYPES);
                        loop {
                            let bytes = serde_json::to_vec(&Reply::Types {
                                version: VERSION,
                                types: types.clone(),
                                omitted,
                            })
                            .expect("serialize type list")
                            .len();
                            if bytes <= REPLY_BYTES || types.is_empty() {
                                break;
                            }
                            let average = bytes / types.len();
                            let drop = ((bytes - REPLY_BYTES) / average.max(1))
                                .max(1)
                                .min(types.len());
                            types.truncate(types.len() - drop);
                            omitted += drop;
                        }
                        Reply::Types {
                            version: VERSION,
                            types,
                            omitted,
                        }
                    }
                    None => loading(),
                }
            }
            Ok(Request::ListType {
                service,
                version,
                mime_type,
                default,
            }) if service == SERVICE
                && version == VERSION
                && associations::valid_mime_type(&mime_type)
                && default
                    .as_deref()
                    .is_none_or(associations::valid_association_id) =>
            {
                if program::handler_types().is_none() {
                    loading()
                } else {
                    let mime_type = mime_type.to_ascii_lowercase();
                    let rows = ranked_programs_for_type(&mime_type, default.as_deref());
                    let status = default.as_deref().map(|id| {
                        default_status(
                            &rows,
                            id,
                            mime_type.starts_with(associations::SCHEME_PREFIX),
                        )
                    });
                    let links = mime_type.starts_with(associations::SCHEME_PREFIX);
                    let (programs, omitted) = bounded_programs(
                        rows.into_iter()
                            .filter(|row| eligible(row, links))
                            .collect(),
                    );
                    Reply::Programs {
                        version: VERSION,
                        programs,
                        omitted,
                        default_status: status,
                    }
                }
            }
            _ => refusal(),
        }
    };
    json_service_reply(request, reply)
}

fn loading() -> Reply {
    Reply::Unavailable {
        version: VERSION,
        reason: "The installed application list is still loading. Refresh the list shortly."
            .to_owned(),
    }
}

fn eligible(row: &OpenWithProgram, links: bool) -> bool {
    row.takes_file
        && (!links || row.kind == OpenWithProgramKind::Entry)
        && row.kind != OpenWithProgramKind::Desktop
}

fn default_status(rows: &[OpenWithProgram], id: &str, links: bool) -> DefaultStatus {
    let matching = rows.iter().find(|row| match row.kind {
        OpenWithProgramKind::Entry => program::launch_key(id) == program::launch_key(&row.program),
        OpenWithProgramKind::App => {
            associations::same_program(id, &seeddesk_association_id(&row.program))
        }
        OpenWithProgramKind::Desktop => false,
    });
    match matching {
        Some(row) if eligible(row, links) => DefaultStatus::Available,
        Some(_) => DefaultStatus::Unsupported,
        None => DefaultStatus::Missing,
    }
}

pub(crate) use seeddesk_desktop_applications::associations::association_sources;

#[cfg(test)]
mod tests;
