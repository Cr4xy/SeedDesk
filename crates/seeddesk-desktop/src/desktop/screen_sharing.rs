//! Screen sharing a person lets a program remember, for programs such as a
//! game-streaming server that must start sharing when nobody is at the
//! computer to answer.
//!
//! Nothing here is remembered until the person turns on **Remember screen
//! sharing** in Settings → Screen sharing. Even then a program is remembered
//! only when it asks to be (`persist_mode` 2), the broker verified who it is,
//! and the person presses **Share and remember** in the ordinary picker,
//! choosing whole displays. Who it is ([`caller_key`]) is the confined
//! application the broker verified (`DesktopServiceOrigin::confined_application`)
//! — a Flatpak by its application id, an application SeedDesk runs sandboxed
//! by its launch — or, for a program outside every sandbox, the
//! system-installed program file it runs (`DesktopServiceOrigin::installed_program`).
//! What is remembered is that identity, the displays, and the digest of a
//! one-time key handed to the program. Every session the
//! key starts replaces it with a new one, so a copied key that is used makes
//! the program's own next start ask again.
//!
//! Remembering never reaches further than a fresh answer would: it covers
//! ScreenCast video only, never remote control; a locked screen still ends
//! sharing and refuses to start it; the sharing indicator and its Stop stay.
//! Turning the setting off forgets every program.

use super::*;

pub(super) const SCREEN_SHARING_SERVICE: &str = "screen_sharing_preferences";
const SERVICE_VERSION: u32 = 1;
/// More programs than anyone streams from; a full list refuses a new one.
pub(super) const MAX_REMEMBERED_PROGRAMS: usize = 16;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScreenSharingPreferences {
    #[serde(default)]
    pub(super) remember: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) programs: Vec<RememberedScreenShare>,
}

impl ScreenSharingPreferences {
    pub(super) fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RememberedScreenShare {
    /// Who is remembered ([`caller_key`]): the installed program file the
    /// broker attested, or a verified confined application's key.
    pub(super) program: String,
    /// The displays shared, by connector name.
    pub(super) displays: Vec<String>,
    /// SHA-256 of the one key that may start the next session.
    pub(super) key: String,
}

/// The session state a ScreenCast `SelectSources` asked to be remembered.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PortalPersistence {
    #[serde(default)]
    pub(super) restore_token: Option<String>,
}

fn new_restore_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

fn key(token: &str) -> String {
    seeddesk_core::digest::hex(seeddesk_core::digest::sha256(token.as_bytes()))
}

/// How a Flatpak is remembered: by the application id its sandbox names.
const FLATPAK_KEY: &str = "flatpak:";
/// How an application SeedDesk runs in its app sandbox is remembered: by its
/// launch's registry id and sandbox application id.
const SANDBOXED_KEY: &str = "seeddesk-app:";

/// Confined keys use a prefix with `:` so they never collide with `/...` program paths.
pub(super) fn caller_key(origin: &DesktopServiceOrigin) -> Option<String> {
    match origin.confined_application.as_deref() {
        Some(ConfinedApplication::Flatpak { application_id }) => {
            Some(format!("{FLATPAK_KEY}{application_id}"))
        }
        Some(ConfinedApplication::Sandboxed {
            application_id,
            sandbox_id,
        }) => Some(format!("{SANDBOXED_KEY}{application_id}:{sandbox_id}")),
        None => origin.installed_program.clone(),
    }
}

/// The name Settings shows for a confined application's key: a Flatpak's
/// application id, or the sandboxed application's own id. A program file is
/// shown as its path and has none.
fn key_name(key: &str) -> Option<&str> {
    if let Some(application) = key.strip_prefix(FLATPAK_KEY) {
        return Some(application);
    }
    key.strip_prefix(SANDBOXED_KEY)
        .and_then(|launch| launch.rsplit_once(':'))
        .map(|(application, _sandbox)| application)
}

pub(super) fn rememberable_program(
    state: &DesktopState,
    origin: &DesktopServiceOrigin,
    persistence: Option<&PortalPersistence>,
) -> Option<String> {
    let program = caller_key(origin)?;
    (persistent_state(state).screen_sharing.remember && persistence.is_some()).then_some(program)
}

/// The displays a remembered program may share again without asking: its
/// key must be the one last handed to it, and every display must be here.
pub(super) fn restorable_displays(
    state: &DesktopState,
    program: &str,
    restore_token: Option<&str>,
) -> Option<Vec<String>> {
    let restore_token = restore_token?;
    let digest = key(restore_token);
    let persistent = persistent_state(state);
    let entry = persistent
        .screen_sharing
        .programs
        .iter()
        .find(|entry| entry.program == program && entry.key == digest)?;
    entry
        .displays
        .iter()
        .all(|display| {
            state
                .displays
                .iter()
                .any(|candidate| candidate.name == *display)
        })
        .then(|| entry.displays.clone())
}

/// Remembers `program` sharing `displays`, replacing what it held, and
/// returns the new key for its next session.
pub(super) fn remember_screen_share(
    state: &mut DesktopState,
    program: &str,
    displays: Vec<String>,
) -> Option<String> {
    let token = new_restore_token();
    let mut persistent = owned_persistent_state(state);
    let sharing = &mut persistent.screen_sharing;
    if !sharing.remember {
        return None;
    }
    sharing.programs.retain(|entry| entry.program != program);
    if sharing.programs.len() >= MAX_REMEMBERED_PROGRAMS {
        return None;
    }
    sharing.programs.push(RememberedScreenShare {
        program: program.to_owned(),
        displays,
        key: key(&token),
    });
    write_persistent_state(state, persistent);
    Some(token)
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    /// A struct variant, so an unknown field beside it is refused too.
    Query {},
    SetRemember {
        remember: bool,
    },
    Forget {
        program: String,
    },
}

/// Parsed manually because serde `flatten` does not support `deny_unknown_fields`.
fn requested_operation(body: &[u8]) -> Option<Operation> {
    let serde_json::Value::Object(mut fields) = serde_json::from_slice(body).ok()? else {
        return None;
    };
    let service = fields.remove("service")?;
    let version = fields.remove("version")?;
    (service == SCREEN_SHARING_SERVICE && version == SERVICE_VERSION)
        .then(|| serde_json::from_value(serde_json::Value::Object(fields)).ok())
        .flatten()
}

#[derive(Serialize)]
struct ProgramRow<'a> {
    program: &'a str,
    /// What Settings names a confined application by, in place of `program`.
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    displays: &'a [String],
}

#[derive(Serialize)]
struct Snapshot<'a> {
    version: u32,
    remember: bool,
    programs: Vec<ProgramRow<'a>>,
    error: Option<&'static str>,
}

fn snapshot(state: &DesktopState, request: u64, error: Option<&'static str>) -> DesktopAction {
    let persistent = persistent_state(state);
    let sharing = &persistent.screen_sharing;
    let body = serde_json::to_vec(&Snapshot {
        version: SERVICE_VERSION,
        remember: sharing.remember,
        programs: sharing
            .programs
            .iter()
            .map(|entry| ProgramRow {
                program: &entry.program,
                name: key_name(&entry.program),
                displays: &entry.displays,
            })
            .collect(),
        error,
    })
    .expect("bounded screen sharing snapshot");
    DesktopAction::AnswerDesktopServiceRequest { request, body }
}

/// Answers a caller other than Settings without describing any program.
pub(super) fn refuse_screen_sharing_service(request: u64) -> DesktopAction {
    let body = serde_json::to_vec(&Snapshot {
        version: SERVICE_VERSION,
        remember: false,
        programs: Vec::new(),
        error: Some("Only Settings can change screen sharing."),
    })
    .expect("bounded screen sharing refusal");
    DesktopAction::AnswerDesktopServiceRequest { request, body }
}

/// Settings → Screen sharing, answered only for the Settings application.
pub(super) fn handle_screen_sharing_service(
    state: &mut DesktopState,
    request: u64,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let Some(operation) = requested_operation(body).filter(|_| !descriptor) else {
        return snapshot(state, request, Some("The request was not understood."));
    };
    let mut persistent = owned_persistent_state(state);
    match operation {
        Operation::Query {} => return snapshot(state, request, None),
        Operation::SetRemember { remember } => {
            persistent.screen_sharing.remember = remember;
            if !remember {
                persistent.screen_sharing.programs.clear();
            }
        }
        Operation::Forget { program } => {
            persistent
                .screen_sharing
                .programs
                .retain(|entry| entry.program != program);
        }
    }
    if persistent == owned_persistent_state(state) {
        return snapshot(state, request, None);
    }
    write_persistent_state(state, persistent);
    desktop_actions([
        snapshot(state, request, None),
        DesktopAction::SavePersistentState { request: None },
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(body: serde_json::Value) -> Option<Operation> {
        requested_operation(&serde_json::to_vec(&body).unwrap())
    }

    #[test]
    fn a_settings_request_names_exactly_one_known_operation() {
        let envelope = |operation: serde_json::Value| {
            let mut body = serde_json::json!({"service": SCREEN_SHARING_SERVICE, "version": 1});
            body.as_object_mut()
                .unwrap()
                .extend(operation.as_object().unwrap().clone());
            body
        };
        assert!(matches!(
            read(envelope(serde_json::json!({"operation": "query"}))),
            Some(Operation::Query {})
        ));
        assert!(matches!(
            read(envelope(
                serde_json::json!({"operation": "set_remember", "remember": true})
            )),
            Some(Operation::SetRemember { remember: true })
        ));
        assert!(matches!(
            read(envelope(
                serde_json::json!({"operation": "forget", "program": "/usr/bin/sunshine"})
            )),
            Some(Operation::Forget { ref program }) if program == "/usr/bin/sunshine"
        ));
        for refused in [
            envelope(serde_json::json!({"operation": "query", "surprise": 1})),
            envelope(serde_json::json!({"operation": "set_remember"})),
            envelope(serde_json::json!({"operation": "unknown"})),
            serde_json::json!({"service": "camera", "version": 1, "operation": "query"}),
            serde_json::json!({"service": SCREEN_SHARING_SERVICE, "version": 2, "operation": "query"}),
            serde_json::json!({"version": 1, "operation": "query"}),
        ] {
            assert!(read(refused.clone()).is_none(), "{refused}");
        }
    }
}
