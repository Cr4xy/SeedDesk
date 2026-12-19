//! GUI-neutral resource opening exchange. Tickets identify one question; the
//! authenticated relay instance, never a payload application ID, owns its answer.
use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;
pub const PORTAL_SERVICE: &str = "resource_open";
pub const CHOICE_SERVICE: &str = "resource_choice";
pub const TICKET_PREFIX: &str = "resource-choice:";
pub const MAX_PENDING: usize = 8;
pub const MAX_HANDLERS: usize = 96;
pub const MAX_PATH: usize = 4096;
pub const MAX_URI: usize = 2048;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Resource {
    File { path: Vec<u8>, directory: bool },
    Uri { uri: Vec<u8> },
}
impl Resource {
    pub fn valid(&self) -> bool {
        match self {
            Self::File { path, .. } => valid_path(path),
            Self::Uri { uri } => uri_scheme(uri).is_some_and(|s| !s.eq_ignore_ascii_case("file")),
        }
    }
}
pub fn valid_path(path: &[u8]) -> bool {
    !path.is_empty()
        && path.len() <= MAX_PATH
        && path[0] == b'/'
        && !path.contains(&0)
        && !path
            .split(|b| *b == b'/')
            .any(|part| part == b".." || part == b".")
}
pub fn valid_scheme(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.as_bytes()[0].is_ascii_alphabetic()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}
/// Inspects the scheme without normalizing or re-encoding the URI's bytes.
pub fn uri_scheme(uri: &[u8]) -> Option<&str> {
    if uri.is_empty() || uri.len() > MAX_URI || uri.iter().any(|b| *b <= 0x20 || *b == 0x7f) {
        return None;
    }
    let colon = uri.iter().position(|b| *b == b':')?;
    let scheme = std::str::from_utf8(&uri[..colon]).ok()?;
    if !valid_scheme(scheme) {
        return None;
    }
    // RFC3986 percent escapes must be whole. All other bytes are retained.
    let mut rest = &uri[colon + 1..];
    while let Some(i) = rest.iter().position(|b| *b == b'%') {
        if rest.get(i + 1).is_none_or(|b| !b.is_ascii_hexdigit())
            || rest.get(i + 2).is_none_or(|b| !b.is_ascii_hexdigit())
        {
            return None;
        }
        rest = &rest[i + 3..];
    }
    Some(scheme)
}
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 255
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}
pub fn valid_ticket(ticket: &str) -> bool {
    ticket
        .strip_prefix(TICKET_PREFIX)
        .is_some_and(crate::user_service_socket::is_lower_hex_32)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgramKind {
    App,
    Entry,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Handler {
    pub kind: ProgramKind,
    pub program: String,
    pub name: String,
    pub detail: String,
    pub claims: bool,
    pub default: bool,
    /// Present only for a verified supported Flatpak desktop entry.
    pub sandbox: Option<String>,
}
impl Handler {
    pub fn association_id(&self) -> String {
        match self.kind {
            ProgramKind::App => format!("seeddesk-{}.desktop", self.program),
            ProgramKind::Entry if self.program.ends_with(".desktop") => self.program.clone(),
            ProgramKind::Entry => format!("{}.desktop", self.program),
        }
    }
    pub fn valid(&self) -> bool {
        valid_id(&self.program)
            && !self.name.is_empty()
            && self.name.len() <= 512
            && self.detail.len() <= 1024
            && self.sandbox.as_deref().is_none_or(valid_id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortalCall {
    pub service: String,
    pub version: u32,
    pub handle: String,
    pub operation: PortalOperation,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum PortalOperation {
    Prepare {
        resource: Resource,
        mime_type: String,
        default: Option<String>,
        ask: bool,
        writable: bool,
        reveal: bool,
        activation_token: Option<String>,
        /// The proven sandbox identity of a confined application asking to
        /// open one of its own files. `default` is then that application's own
        /// remembered choice for the type, never the shared default program.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller: Option<String>,
        /// The file's usual program runs it: a Windows program, a Java
        /// archive or an AppImage. It is always asked about, and the question
        /// offers no Always for its type.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        runs_when_opened: bool,
        /// The session's own opener asked, for a file the person opened: the
        /// program picked is remembered for this exact file alone, which the
        /// question says. Only with `runs_when_opened` and no `caller`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        remember_file: bool,
    },
    Handoff {
        resource: Resource,
    },
    /// Read an existing exact-resource receipt without publishing a launch.
    HandoffReceipt {
        resource: Resource,
    },
    Complete {
        saved: bool,
        warning: Option<String>,
    },
    Fail {
        reason: String,
    },
    Cancel,
    SchemeSupported {
        scheme: String,
        default: Option<String>,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub enum PortalReply {
    Selected { handler: Handler, persist: bool },
    HandedOff { application: String },
    Supported { supported: bool },
    Accepted,
    Cancelled,
    Unavailable { reason: String },
}
/// What answering Always in a question changes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Remember {
    /// The shared default program for the type.
    #[default]
    Default,
    /// Only what opens the type when this sandboxed application asks again.
    Caller { application: String },
    /// Nothing: a file of this type from this caller is always asked about,
    /// so the question offers no Always.
    Never,
    /// Only the program that opens this one file the next time the person
    /// opens it, while it is still the same file. The question offers no
    /// Always: the file's usual program runs it.
    ThisFile,
}
impl Remember {
    pub fn offers_always(&self) -> bool {
        matches!(self, Self::Default | Self::Caller { .. })
    }
}
impl Remember {
    pub fn is_default(&self) -> bool {
        matches!(self, Self::Default)
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Question {
    pub resource: Resource,
    pub mime_type: String,
    pub handlers: Vec<Handler>,
    pub omitted: usize,
    pub writable: bool,
    #[serde(default, skip_serializing_if = "Remember::is_default")]
    pub remember: Remember,
}
impl Question {
    pub fn valid(&self) -> bool {
        self.resource.valid()
            && match &self.remember {
                Remember::Default => true,
                // Only a confined caller's own file is remembered per caller.
                Remember::Caller { application } => {
                    valid_id(application)
                        && matches!(
                            self.resource,
                            Resource::File {
                                directory: false,
                                ..
                            }
                        )
                }
                Remember::Never | Remember::ThisFile => matches!(
                    self.resource,
                    Resource::File {
                        directory: false,
                        ..
                    }
                ),
            }
            && self.mime_type.len() <= 255
            && self
                .mime_type
                .split_once('/')
                .is_some_and(|(kind, subtype)| {
                    !kind.is_empty()
                        && !subtype.is_empty()
                        && !subtype.contains('/')
                        && self
                            .mime_type
                            .bytes()
                            .all(|b| b.is_ascii_graphic() && b != b';')
                })
            && match &self.resource {
                Resource::Uri { uri } => uri_scheme(uri).is_some_and(|scheme| {
                    self.mime_type == format!("x-scheme-handler/{}", scheme.to_ascii_lowercase())
                }),
                Resource::File {
                    directory: true, ..
                } => self.mime_type == "inode/directory",
                _ => true,
            }
            && self.handlers.len() <= MAX_HANDLERS
            && self.handlers.iter().all(Handler::valid)
            && self.handlers.iter().enumerate().all(|(i, h)| {
                !self.handlers[..i]
                    .iter()
                    .any(|p| p.kind == h.kind && p.program == h.program)
            })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChoiceCall {
    pub service: String,
    pub version: u32,
    pub ticket: String,
    pub operation: ChoiceOperation,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum ChoiceOperation {
    Claim,
    Status,
    Select {
        kind: ProgramKind,
        program: String,
        persist: bool,
        activation_token: Option<String>,
    },
    Cancel,
    Acknowledge,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub enum ChoiceReply {
    Asked {
        question: Question,
    },
    HandingOff,
    Completed {
        application: String,
        saved: bool,
        warning: Option<String>,
    },
    Cancelled,
    Unavailable {
        reason: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resources_preserve_exact_bytes_and_refuse_local_uri_and_invalid_escapes() {
        let bytes = b"HTTPS://example.test/a%2Fb?q=x&z=$HOME#fragment".to_vec();
        let resource = Resource::Uri { uri: bytes.clone() };
        assert!(resource.valid());
        let roundtrip: Resource =
            serde_json::from_slice(&serde_json::to_vec(&resource).unwrap()).unwrap();
        assert_eq!(roundtrip, Resource::Uri { uri: bytes });
        for uri in [
            b"file:///tmp/a".as_slice(),
            b"FILE:/tmp/a",
            b"https://a/%",
            b"https://a/%GG",
            b"https://a/\n",
            b"/tmp/a",
        ] {
            assert!(!Resource::Uri { uri: uri.to_vec() }.valid());
        }
        assert!(Resource::File {
            path: b"/tmp/nonutf8-\xff".to_vec(),
            directory: false
        }
        .valid());
        assert!(!valid_path(b"/tmp/../secret"));
    }
    #[test]
    fn tickets_and_handler_identities_are_distinct_from_display_names() {
        assert!(valid_ticket(
            "resource-choice:0123456789abcdef0123456789abcdef"
        ));
        assert!(!valid_ticket(
            "file-chooser:0123456789abcdef0123456789abcdef"
        ));
        let h = Handler {
            kind: ProgramKind::Entry,
            program: "org.example.Editor".into(),
            name: "Friendly editor".into(),
            detail: String::new(),
            claims: true,
            default: false,
            sandbox: None,
        };
        assert_eq!(h.association_id(), "org.example.Editor.desktop");
        assert!(h.valid());
        let mut qualified = h;
        qualified.program = "org.example.Editor.desktop.desktop".into();
        assert_eq!(qualified.association_id(), qualified.program);
    }
    #[test]
    fn remembering_is_per_caller_only_for_a_file_and_absent_means_the_shared_default() {
        let file = Question {
            resource: Resource::File {
                path: b"/home/person/report.txt".to_vec(),
                directory: false,
            },
            mime_type: "text/plain".into(),
            handlers: Vec::new(),
            omitted: 0,
            writable: false,
            remember: Remember::Default,
        };
        let text = serde_json::to_string(&file).unwrap();
        assert!(!text.contains("remember"));
        assert_eq!(serde_json::from_str::<Question>(&text).unwrap(), file);
        for remember in [
            Remember::Caller {
                application: "org.example.Sandboxed".into(),
            },
            Remember::Never,
        ] {
            let mut question = file.clone();
            question.remember = remember.clone();
            assert!(question.valid());
            let roundtrip: Question =
                serde_json::from_slice(&serde_json::to_vec(&question).unwrap()).unwrap();
            assert_eq!(roundtrip, question);
            let mut folder = question.clone();
            folder.resource = Resource::File {
                path: b"/home/person".to_vec(),
                directory: true,
            };
            folder.mime_type = "inode/directory".into();
            assert!(!folder.valid());
            let mut link = question;
            link.resource = Resource::Uri {
                uri: b"https://example.test/".to_vec(),
            };
            link.mime_type = "x-scheme-handler/https".into();
            assert!(!link.valid());
        }
        let mut forged = file;
        forged.remember = Remember::Caller {
            application: "../elsewhere".into(),
        };
        assert!(!forged.valid());
    }
    #[test]
    fn chooser_confirmation_wire_preserves_token_and_rejects_payload_identity() {
        let call = ChoiceCall {
            service: CHOICE_SERVICE.into(),
            version: VERSION,
            ticket: "resource-choice:0123456789abcdef0123456789abcdef".into(),
            operation: ChoiceOperation::Select {
                kind: ProgramKind::Entry,
                program: "org.example.Browser".into(),
                persist: true,
                activation_token: Some("exact-compositor-token".into()),
            },
        };
        let bytes = serde_json::to_vec(&call).unwrap();
        assert_eq!(serde_json::from_slice::<ChoiceCall>(&bytes).unwrap(), call);
        let mut forged = serde_json::to_value(&call).unwrap();
        forged["application_id"] = "chosen-by-client".into();
        assert!(serde_json::from_value::<ChoiceCall>(forged).is_err());
    }
}
