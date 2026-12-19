//! The desktop lists programs and owns launches as non-child processes; "Always open with" writes
//! [Default Applications] in mimeapps.list (as xdg-mime default does). Repository apps lack desktop
//! entries, so they record under a SeedDesk-specific ID honoured by the desktop opener before the
//! system opener.

use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::associations::{SEEDDESK_ASSOCIATION_PREFIX, SEEDDESK_ASSOCIATION_SUFFIX};

const OPEN_WITH_SERVICE_VERSION: u32 = 1;
const XDG_MIME: &str = "/usr/bin/xdg-mime";

/// Which of the desktop's three tables a program came from, which is also
/// how it is started and how a choice of it is recorded.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgramKind {
    /// A repository app, by its catalog identity.
    App,
    /// An installed program, by its desktop-file identity.
    Entry,
    /// One of the desktop's own applications, by its registry identity.
    Desktop,
}

/// Files stay raw byte paths (Linux filenames are byte strings) and links stay un-reencoded URIs so
/// original encoding reaches the opener. Requests must carry exactly one of them; the desktop
/// refuses both or neither.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resource<'a> {
    File(&'a Path),
    Link(&'a str),
}

impl<'a> Resource<'a> {
    #[must_use]
    pub fn path_bytes(self) -> &'a [u8] {
        match self {
            Self::File(path) => path.as_os_str().as_bytes(),
            Self::Link(_) => &[],
        }
    }

    #[must_use]
    pub fn uri_bytes(self) -> Option<&'a [u8]> {
        match self {
            Self::File(_) => None,
            Self::Link(uri) => Some(uri.as_bytes()),
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Program {
    pub kind: ProgramKind,
    pub program: String,
    pub name: String,
    pub detail: String,
    /// Whether the program says it opens this kind of file.
    pub claims: bool,
    /// Whether the program can be handed a file at all. One that cannot is
    /// still offered; choosing it starts the program on its own.
    pub takes_file: bool,
    pub default: bool,
}

impl Program {
    /// Returns the association-table ID (ending in .desktop for installed apps) or None if
    /// unrecordable. Recording the row's activation ID without .desktop writes an entry other
    /// programs and the desktop opener silently ignore.
    pub fn association_id(&self) -> Option<String> {
        match self.kind {
            ProgramKind::App => Some(format!(
                "{SEEDDESK_ASSOCIATION_PREFIX}{}{SEEDDESK_ASSOCIATION_SUFFIX}",
                self.program
            )),
            ProgramKind::Entry if self.program.ends_with(SEEDDESK_ASSOCIATION_SUFFIX) => {
                Some(self.program.clone())
            }
            ProgramKind::Entry => Some(format!("{}{SEEDDESK_ASSOCIATION_SUFFIX}", self.program)),
            ProgramKind::Desktop => None,
        }
    }
}

/// What the desktop offers for one file, best guess first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Programs {
    pub mime_type: String,
    pub programs: Vec<Program>,
    /// How many of the least likely programs did not fit in the answer.
    pub omitted: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opened {
    pub application: String,
    pub took_file: bool,
    pub remembered: Option<Result<(), String>>,
}

#[derive(Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum OpenWithRequest<'a> {
    List {
        service: &'static str,
        version: u32,
        path: &'a [u8],
        #[serde(skip_serializing_if = "Option::is_none")]
        uri: Option<&'a [u8]>,
        mime_type: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        default: Option<&'a str>,
    },
    Open {
        service: &'static str,
        version: u32,
        path: &'a [u8],
        #[serde(skip_serializing_if = "Option::is_none")]
        uri: Option<&'a [u8]>,
        mime_type: &'a str,
        kind: ProgramKind,
        program: &'a str,
    },
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
enum OpenWithReply {
    Programs {
        version: u32,
        programs: Vec<Program>,
        omitted: usize,
    },
    Opened {
        version: u32,
        application: String,
        took_file: bool,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

pub fn programs(path: &Path) -> Result<Programs, String> {
    let mime_type = crate::open_file::query_mime_type(path).map_err(|reason| {
        format!(
            "SeedDesk could not identify what kind of file this is ({reason}), so it cannot say which programs open it."
        )
    })?;
    let default = query_default(&mime_type);
    programs_with(
        Resource::File(path),
        &mime_type,
        default.as_deref(),
        crate::desktop_service::call,
    )
}

pub fn link_programs(uri: &str) -> Result<Programs, String> {
    let mime_type = link_type(uri)?;
    let default = query_default(&mime_type);
    programs_with(
        Resource::Link(uri),
        &mime_type,
        default.as_deref(),
        crate::desktop_service::call,
    )
}

pub fn link_type(uri: &str) -> Result<String, String> {
    let scheme = uri
        .split_once(':')
        .map(|(scheme, _)| scheme)
        .filter(|scheme| {
            !scheme.is_empty()
                && scheme.starts_with(|first: char| first.is_ascii_alphabetic())
                && scheme
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
        })
        .ok_or_else(|| {
            "That link names no kind of address this machine can answer. Check the address, then try again."
                .to_owned()
        })?;
    Ok(crate::associations::scheme_type(scheme))
}

fn programs_with(
    resource: Resource<'_>,
    mime_type: &str,
    default: Option<&str>,
    call: impl FnOnce(&[u8]) -> Result<Vec<u8>, String>,
) -> Result<Programs, String> {
    let request = serde_json::to_vec(&OpenWithRequest::List {
        service: "open_with",
        version: OPEN_WITH_SERVICE_VERSION,
        path: resource.path_bytes(),
        uri: resource.uri_bytes(),
        mime_type,
        default,
    })
    .map_err(|error| {
        eprintln!("File Explorer could not prepare an open-with request: {error}");
        "File Explorer could not prepare to list programs for this file. Close and reopen File Explorer, then try again."
            .to_owned()
    })?;
    match reply(call(&request)?)? {
        OpenWithReply::Programs {
            version: OPEN_WITH_SERVICE_VERSION,
            programs,
            omitted,
        } => Ok(Programs {
            mime_type: mime_type.to_owned(),
            programs,
            omitted,
        }),
        OpenWithReply::Unavailable {
            version: OPEN_WITH_SERVICE_VERSION,
            reason,
        } => Err(reason),
        other => Err(disagreement(&other)),
    }
}

/// Records the default only after the program starts so a failing launch never becomes default;
/// failure to record is reported in Opened::remembered without undoing or failing the open.
pub fn open(
    path: &Path,
    mime_type: &str,
    program: &Program,
    always: bool,
) -> Result<Opened, String> {
    open_resource(Resource::File(path), mime_type, program, always)
}

pub fn open_resource(
    resource: Resource<'_>,
    mime_type: &str,
    program: &Program,
    always: bool,
) -> Result<Opened, String> {
    open_resource_with(
        resource,
        mime_type,
        program,
        always,
        crate::desktop_service::call,
    )
}

pub fn open_resource_with(
    resource: Resource<'_>,
    mime_type: &str,
    program: &Program,
    always: bool,
    call: impl FnOnce(&[u8]) -> Result<Vec<u8>, String>,
) -> Result<Opened, String> {
    let request = serde_json::to_vec(&OpenWithRequest::Open {
        service: "open_with",
        version: OPEN_WITH_SERVICE_VERSION,
        path: resource.path_bytes(),
        uri: resource.uri_bytes(),
        mime_type,
        kind: program.kind,
        program: &program.program,
    })
    .map_err(|error| {
        eprintln!("File Explorer could not prepare an open-with request: {error}");
        "File Explorer could not prepare to open this file. Close and reopen File Explorer, then try again."
            .to_owned()
    })?;
    let (application, took_file) = match reply(call(&request)?)? {
        OpenWithReply::Opened {
            version: OPEN_WITH_SERVICE_VERSION,
            application,
            took_file,
        } => (application, took_file),
        OpenWithReply::Unavailable {
            version: OPEN_WITH_SERVICE_VERSION,
            reason,
        } => return Err(reason),
        other => return Err(disagreement(&other)),
    };
    let remembered = always.then(|| match program.association_id() {
        Some(association) => record_default(mime_type, &association),
        None => Err(format!(
            "{application} cannot be made the default for this kind of file."
        )),
    });
    Ok(Opened {
        application,
        took_file,
        remembered,
    })
}

/// Maps a recorded association ID back to an Open-request target. SeedDesk apps have no .desktop
/// file on disk, so they are separated here before a system opener would report them missing.
pub fn recorded_program(association: &str) -> Option<(ProgramKind, String)> {
    if !valid_association_id(association) {
        return None;
    }
    if let Some(app) = association
        .strip_prefix(SEEDDESK_ASSOCIATION_PREFIX)
        .and_then(|rest| rest.strip_suffix(SEEDDESK_ASSOCIATION_SUFFIX))
    {
        return (!app.is_empty()).then(|| (ProgramKind::App, app.to_owned()));
    }
    // Strip .desktop to hand back the desktop's activation identity; the desktop tolerates either,
    // but converting here isolates the two ID vocabularies.
    association
        .strip_suffix(SEEDDESK_ASSOCIATION_SUFFIX)
        .filter(|program| !program.is_empty())
        .map(|program| (ProgramKind::Entry, program.to_owned()))
}

pub fn open_recorded(path: &Path, mime_type: &str, association: &str) -> Result<Opened, String> {
    let Some((kind, program)) = recorded_program(association) else {
        return Err(format!(
            "{association} is not a program this desktop can start."
        ));
    };
    open(
        path,
        mime_type,
        &Program {
            kind,
            program,
            name: association.to_owned(),
            detail: String::new(),
            claims: true,
            takes_file: true,
            default: true,
        },
        false,
    )
}

fn reply(answer: Vec<u8>) -> Result<OpenWithReply, String> {
    serde_json::from_slice::<OpenWithReply>(&answer).map_err(|error| {
        eprintln!("File Explorer received an invalid open-with answer: {error}");
        "SeedDesk could not understand the desktop's answer about programs for this file. Close and reopen File Explorer, then try again."
            .to_owned()
    })
}

fn disagreement(reply: &OpenWithReply) -> String {
    let version = match reply {
        OpenWithReply::Programs { version, .. }
        | OpenWithReply::Opened { version, .. }
        | OpenWithReply::Unavailable { version, .. } => *version,
    };
    eprintln!("File Explorer received open-with answer version {version}");
    "File Explorer and the desktop do not agree about how to choose a program for this file. Close and reopen File Explorer, then try again."
        .to_owned()
}

/// How long the system's association lookup may take before it is taken to
/// name nothing, as long as the file-type check may.
const DEFAULT_PATIENCE: std::time::Duration = seeddesk_tool_sandbox::file_type::PATIENCE;
/// The most of its answer read: one or a few desktop-file identities.
const MAXIMUM_DEFAULT_ANSWER: usize = 1024;

fn query_default(mime_type: &str) -> Option<String> {
    use crate::wait::{bounded_output, Bounded, Output};
    let deadline = std::time::Instant::now() + DEFAULT_PATIENCE;
    let mut command = Command::new(XDG_MIME);
    command
        .args(["query", "default", mime_type])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    seeddesk_tool_sandbox::descriptor_limit::for_child(&mut command);
    let Bounded::Finished { status, output } = bounded_output(
        &mut command,
        Output::Stdout,
        MAXIMUM_DEFAULT_ANSWER,
        &|| deadline.checked_duration_since(std::time::Instant::now()),
    )
    .ok()?
    else {
        return None;
    };
    if !status.success() {
        return None;
    }
    let answer = std::str::from_utf8(&output).ok()?.trim();
    let first = answer.split(';').next().unwrap_or("").trim();
    valid_association_id(first).then(|| first.to_owned())
}

fn valid_association_id(value: &str) -> bool {
    crate::associations::valid_association_id(value)
}

pub fn record_default(mime_type: &str, desktop_id: &str) -> Result<(), String> {
    crate::associations::set_default(&[mime_type.to_owned()], desktop_id)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    fn program(kind: ProgramKind, id: &str) -> Program {
        Program {
            kind,
            program: id.to_owned(),
            name: id.to_owned(),
            detail: String::new(),
            claims: false,
            takes_file: true,
            default: false,
        }
    }

    /// A row names a program by the identity the desktop starts it with; an
    /// association table names it by its Desktop File ID. Recording the first
    /// spelling writes a line nothing on this machine reads back.
    #[test]
    fn a_choice_is_recorded_under_the_identity_the_table_can_name() {
        assert_eq!(
            program(ProgramKind::App, "paint")
                .association_id()
                .as_deref(),
            Some("seeddesk-paint.desktop")
        );
        assert_eq!(
            program(ProgramKind::Entry, "org.gnome.TextEditor")
                .association_id()
                .as_deref(),
            Some("org.gnome.TextEditor.desktop")
        );
        assert_eq!(
            program(ProgramKind::Entry, "org.gnome.TextEditor.desktop")
                .association_id()
                .as_deref(),
            Some("org.gnome.TextEditor.desktop"),
            "a row that already carries the file identity is not doubled"
        );
        assert_eq!(
            program(ProgramKind::Desktop, "mutator").association_id(),
            None
        );
    }

    #[test]
    fn what_a_choice_is_recorded_as_is_what_starts_it_again() {
        for (kind, listed, recorded, started) in [
            (
                ProgramKind::Entry,
                "org.gnome.TextEditor",
                "org.gnome.TextEditor.desktop",
                "org.gnome.TextEditor",
            ),
            (
                ProgramKind::App,
                "notepad",
                "seeddesk-notepad.desktop",
                "notepad",
            ),
        ] {
            let identity = program(kind, listed)
                .association_id()
                .expect("this program can be recorded");
            assert_eq!(identity, recorded);
            assert_eq!(
                recorded_program(&identity),
                Some((kind, started.to_owned())),
                "{recorded} did not name the program it was recorded for"
            );
        }
    }

    #[test]
    fn the_list_request_carries_the_file_its_type_and_todays_default() {
        let sent = RefCell::new(Vec::new());
        let answer = programs_with(
            Resource::File(Path::new("/home/person/notes.txt")),
            "text/plain",
            Some("editor.desktop"),
            |request| {
                sent.borrow_mut().extend_from_slice(request);
                Ok(br#"{"result":"programs","version":1,"programs":[{"kind":"entry","program":"editor.desktop","name":"Editor","detail":"Edit text","claims":true,"takes_file":true,"default":true}],"omitted":2}"#.to_vec())
            },
        )
        .unwrap();
        let request: serde_json::Value = serde_json::from_slice(&sent.borrow()).unwrap();
        assert_eq!(request["service"], "open_with");
        assert_eq!(request["version"], 1);
        assert_eq!(request["operation"], "list");
        assert_eq!(request["mime_type"], "text/plain");
        assert_eq!(request["default"], "editor.desktop");
        assert_eq!(
            request["path"],
            serde_json::json!(b"/home/person/notes.txt")
        );
        assert_eq!(answer.mime_type, "text/plain");
        assert_eq!(answer.omitted, 2);
        assert_eq!(answer.programs.len(), 1);
        assert_eq!(answer.programs[0].name, "Editor");
        assert!(answer.programs[0].default);

        let refused = programs_with(
            Resource::File(Path::new("/home/person/notes.txt")),
            "text/plain",
            None,
            |_| Ok(br#"{"result":"unavailable","version":1,"reason":"No display."}"#.to_vec()),
        )
        .unwrap_err();
        assert_eq!(refused, "No display.");
        let disagreed = programs_with(
            Resource::File(Path::new("/home/person/notes.txt")),
            "text/plain",
            None,
            |_| Ok(br#"{"result":"programs","version":7,"programs":[],"omitted":0}"#.to_vec()),
        )
        .unwrap_err();
        assert!(disagreed.contains("do not agree"), "{disagreed}");
    }

    #[test]
    fn a_link_request_carries_the_uri_rather_than_a_path() {
        let sent = RefCell::new(Vec::new());
        programs_with(
            Resource::Link("mailto:someone@example.com?subject=one%20two&cc=a@b"),
            "x-scheme-handler/mailto",
            Some("mail.desktop"),
            |request| {
                sent.borrow_mut().extend_from_slice(request);
                Ok(br#"{"result":"programs","version":1,"programs":[],"omitted":0}"#.to_vec())
            },
        )
        .unwrap();
        let request: serde_json::Value = serde_json::from_slice(&sent.borrow()).unwrap();
        assert_eq!(request["mime_type"], "x-scheme-handler/mailto");
        assert_eq!(request["path"], serde_json::json!([] as [u8; 0]));
        assert_eq!(
            request["uri"],
            serde_json::json!(b"mailto:someone@example.com?subject=one%20two&cc=a@b".to_vec())
        );
    }

    #[test]
    fn a_links_kind_is_its_scheme_and_a_link_without_one_is_refused() {
        assert_eq!(
            link_type("HTTPS://example.com/a?b=c#d").unwrap(),
            "x-scheme-handler/https"
        );
        assert_eq!(link_type("mailto:a@b").unwrap(), "x-scheme-handler/mailto");
        assert!(link_type("/home/person/notes.txt").is_err());
        assert!(link_type("4chan:x").is_err());
        assert!(link_type(":empty").is_err());
    }

    #[test]
    fn a_recorded_identity_names_the_program_that_can_be_started_again() {
        assert_eq!(
            recorded_program("vlc.desktop"),
            Some((ProgramKind::Entry, "vlc".to_owned()))
        );
        assert_eq!(
            recorded_program("seeddesk-paint.desktop"),
            Some((ProgramKind::App, "paint".to_owned()))
        );
        assert_eq!(recorded_program("seeddesk-.desktop"), None);
        assert_eq!(recorded_program(".desktop"), None);
        assert_eq!(recorded_program("not-a-desktop-entry"), None);
        assert_eq!(recorded_program("../etc/passwd"), None);
    }
}
