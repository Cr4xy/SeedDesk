//! Kept permissions for apps that touch SeedDesk's own files, and the
//! Settings service that lists and forgets them.
//!
//! Nothing here refuses access: when a sandboxed repository app or a Flatpak
//! reaches for a place that is, lies in or holds SeedDesk's own files, the
//! desktop asks the person on the protected question card. Pressing **Always
//! allow** records `(app, place, write)` in [`PersistentState::own_files_allowed`],
//! bounded to [`MAX_KEPT_OWN_FILES`], and later openings of the same app inside
//! that real walked path with no greater access pass without asking again.

use super::*;
use seeddesk_core::desktop_protocol::{
    valid_kept_open_path_bytes, ConfinedApplication, KeptOpenPath, OpenPathLinkQuestion,
    MAX_KEPT_OWN_FILES,
};
use seeddesk_core::protected_places::Standing;

pub(super) const OWN_FILES_SERVICE: &str = "own_files";
pub(super) const OWN_FILES_SERVICE_VERSION: u32 = 1;
/// Maximum stored own-files rows per card in generation state; additional
/// places are summarized by count and strongest standing so large picks never
/// fail validation or grow session state without bound.
pub(super) const MAX_STORED_OWN_FILES_ROWS: usize =
    seeddesk_core::desktop_protocol::MAX_OPEN_PATH_LINK_QUESTIONS;
/// Soft byte budget across stored pure own-files paths in one card (the first
/// row is always kept even if a single path is up to `PATH_MAX`).
pub(super) const MAX_STORED_OWN_FILES_BYTES: usize = 8 * 1024;

pub(super) fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}

pub(super) fn standing_rank(standing: &Standing) -> u8 {
    match standing {
        Standing::Store(_) => 3,
        Standing::HoldsStore(_) => 2,
        Standing::Checkout => 1,
        Standing::Free => 0,
    }
}

pub(super) fn standing_without_path(standing: &Standing) -> Standing {
    match standing {
        Standing::Store(_) => Standing::Store(PathBuf::new()),
        Standing::HoldsStore(_) => Standing::HoldsStore(PathBuf::new()),
        Standing::Checkout => Standing::Checkout,
        Standing::Free => Standing::Free,
    }
}

pub(super) fn stronger_standing(
    current: Option<Standing>,
    candidate: &Standing,
) -> Option<Standing> {
    if candidate.is_free() {
        return current;
    }
    match current {
        Some(existing) if standing_rank(&existing) >= standing_rank(candidate) => Some(existing),
        _ => Some(standing_without_path(candidate)),
    }
}

/// One kept **Always allow** answer stored in durable desktop settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct KeptOwnFiles {
    pub(super) app: ConfinedApplication,
    pub(super) place: Vec<u8>,
    #[serde(default)]
    pub(super) write: bool,
}

/// One protected path discovered on an in-flight dragged file transfer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OwnFilesTransferPlace {
    pub(super) path: Vec<u8>,
    pub(super) standing: Standing,
}

/// A dragged file transfer waiting on the protected question card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OwnFilesTransfer {
    pub(super) request: u64,
    pub(super) recipient: String,
    pub(super) places: Vec<OwnFilesTransferPlace>,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub(super) more: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) strongest: Option<Standing>,
}

/// Summarizes protected dragged paths into a bounded set of stored rows, the
/// count of omitted places, and the strongest standing across all places.
pub(super) fn summarize_transfer_places(
    raw: &[(PathBuf, Standing)],
) -> (Vec<OwnFilesTransferPlace>, usize, Option<Standing>) {
    let mut places = Vec::new();
    let mut more = 0usize;
    let mut strongest: Option<Standing> = None;
    let mut stored_bytes = 0usize;
    for (path, standing) in raw {
        if standing.is_free() {
            continue;
        }
        strongest = stronger_standing(strongest, standing);
        let bytes = path.as_os_str().as_bytes().to_vec();
        if places.len() < MAX_STORED_OWN_FILES_ROWS
            && (places.is_empty()
                || stored_bytes.saturating_add(bytes.len()) <= MAX_STORED_OWN_FILES_BYTES)
        {
            stored_bytes = stored_bytes.saturating_add(bytes.len());
            places.push(OwnFilesTransferPlace {
                path: bytes,
                standing: standing_without_path(standing),
            });
        } else {
            more = more.saturating_add(1);
        }
    }
    if more == 0 {
        strongest = None;
    }
    (places, more, strongest)
}

/// Checks waiting dragged-transfer own-files cards in generation state.
pub(super) fn validate_own_files_transfers(transfers: &[OwnFilesTransfer]) -> Result<()> {
    if transfers.len() > seeddesk_core::desktop_protocol::MAX_TRANSFER_MEDIATIONS {
        bail!("waiting dragged own-files questions exceed their bound");
    }
    let mut requests = BTreeSet::new();
    for transfer in transfers {
        if transfer.request == 0
            || !requests.insert(transfer.request)
            || transfer.recipient.is_empty()
            || transfer.recipient.len() > 256
            || transfer.recipient.chars().any(char::is_control)
            || transfer.places.is_empty()
            || transfer.places.len() > MAX_STORED_OWN_FILES_ROWS
            || transfer
                .places
                .iter()
                .any(|place| path_from_bytes(&place.path).is_none() || place.standing.is_free())
            || transfer.strongest.as_ref().is_some_and(Standing::is_free)
            || (transfer.more > 0 && transfer.strongest.is_none())
        {
            bail!("waiting dragged own-files question is malformed");
        }
    }
    Ok(())
}

/// A resource-opener request for a Flatpak waiting on the protected question card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OwnFilesOpenQuestion {
    pub(super) id: u64,
    pub(super) program: String,
    pub(super) sandbox_id: String,
    pub(super) target: Vec<u8>,
    pub(super) standing: Standing,
    pub(super) write: bool,
}

/// Checks the saved own-files entries when durable settings are validated.
pub(super) fn validate_saved_own_files(persistent: &PersistentState) -> Result<()> {
    if persistent.own_files_allowed.len() > MAX_KEPT_OWN_FILES {
        bail!("saved own-files permissions exceed their bound");
    }
    for (index, entry) in persistent.own_files_allowed.iter().enumerate() {
        if !entry.app.is_bounded() || !valid_kept_open_path_bytes(&entry.place) {
            bail!("saved own-files permission entry is malformed");
        }
        if persistent.own_files_allowed[..index]
            .iter()
            .any(|earlier| earlier.app == entry.app && earlier.place == entry.place)
        {
            bail!("saved own-files permissions contain a duplicate entry");
        }
    }
    Ok(())
}

/// Whether `walked` (a link-free real path) and `write` access are already
/// covered by a kept **Always allow** entry for `app`.
pub(super) fn own_files_covered(
    state: &DesktopState,
    app: &ConfinedApplication,
    walked: &[u8],
    write: bool,
) -> bool {
    let target = Path::new(OsStr::from_bytes(walked));
    persistent_state(state)
        .own_files_allowed
        .iter()
        .any(|kept| {
            kept.app == *app
                && (!write || kept.write)
                && valid_kept_open_path_bytes(&kept.place)
                && target.starts_with(Path::new(OsStr::from_bytes(&kept.place)))
        })
}

/// Whether keeping `places` for `app` would exceed [`MAX_KEPT_OWN_FILES`].
pub(super) fn own_files_limit_reached(
    state: &DesktopState,
    app: &ConfinedApplication,
    places: &[&[u8]],
) -> bool {
    let persistent = persistent_state(state);
    let existing = persistent.own_files_allowed.len();
    if existing < MAX_KEPT_OWN_FILES {
        let mut needed = 0usize;
        let mut distinct: Vec<&[u8]> = Vec::new();
        for &place in places {
            if distinct.contains(&place) {
                continue;
            }
            distinct.push(place);
            if !persistent
                .own_files_allowed
                .iter()
                .any(|kept| kept.app == *app && kept.place.as_slice() == place)
            {
                needed += 1;
            }
        }
        return existing + needed > MAX_KEPT_OWN_FILES;
    }
    places.iter().any(|place| {
        !persistent
            .own_files_allowed
            .iter()
            .any(|kept| kept.app == *app && kept.place.as_slice() == *place)
    })
}

/// Records **Always allow** for `(app, place, write)`. Upgrades an existing
/// entry's write flag in place; returns `false` without modifying saved
/// settings when the list already holds [`MAX_KEPT_OWN_FILES`] entries or the
/// saved settings would outgrow their wire bound.
pub(super) fn keep_own_files(
    state: &mut DesktopState,
    app: ConfinedApplication,
    place: Vec<u8>,
    write: bool,
) -> bool {
    if !app.is_bounded() || !valid_kept_open_path_bytes(&place) {
        return false;
    }
    let held = persistent_state(state);
    let mut candidate = PersistentState::clone(&held);
    if let Some(existing) = candidate
        .own_files_allowed
        .iter_mut()
        .find(|entry| entry.app == app && entry.place == place)
    {
        existing.write |= write;
    } else if candidate.own_files_allowed.len() < MAX_KEPT_OWN_FILES {
        candidate
            .own_files_allowed
            .push(KeptOwnFiles { app, place, write });
    } else {
        return false;
    }
    if !persistent_state_fits(&candidate) {
        return false;
    }
    if state.persistent_state.is_null() || candidate != *held {
        write_persistent_state(state, candidate);
    }
    true
}

/// Derives the active catalog's sandbox identity for a repository app, if it
/// is present and belongs to an asset repository.
pub(super) fn catalog_sandbox_id(application_id: &str) -> Option<String> {
    catalog_applications().iter().find_map(|app| {
        if app.id != application_id {
            return None;
        }
        app.repository.as_deref().map(|repository| {
            seeddesk_core::app_sandbox_launch::sandbox_flatpak_app_id(repository, &app.id)
        })
    })
}

fn catalog_matches_sandboxed(
    catalog: &[RepositoryApplication],
    application_id: &str,
    sandbox_id: &str,
) -> bool {
    catalog.iter().any(|app| {
        app.id == application_id
            && app.repository.as_deref().is_some_and(|repository| {
                seeddesk_core::app_sandbox_launch::sandbox_flatpak_app_id(repository, &app.id)
                    == sandbox_id
            })
    })
}

/// Kept open-path entries to send with a sandboxed repository app launch.
/// Matches both the registry id and the sandbox id derived from the app's
/// current repository so a different repository reusing the same app id never
/// inherits kept access.
pub(super) fn kept_open_paths_for_launch(
    state: &DesktopState,
    application_id: &str,
) -> Vec<KeptOpenPath> {
    let Some(expected_sandbox_id) = catalog_sandbox_id(application_id) else {
        return Vec::new();
    };
    persistent_state(state)
        .own_files_allowed
        .iter()
        .filter(|kept| {
            matches!(
                &kept.app,
                ConfinedApplication::Sandboxed {
                    application_id: kept_id,
                    sandbox_id: kept_sandbox,
                } if kept_id == application_id && *kept_sandbox == expected_sandbox_id
            ) && valid_kept_open_path_bytes(&kept.place)
        })
        .take(MAX_KEPT_OWN_FILES)
        .map(|kept| KeptOpenPath {
            place: kept.place.clone(),
            write: kept.write,
        })
        .collect()
}

/// Kept places for one confined application (used by File Explorer's chooser
/// so its broad-folder question stays when the desktop card will not follow).
pub(super) fn kept_places_for_confined(
    state: &DesktopState,
    app: &ConfinedApplication,
) -> Vec<Vec<u8>> {
    persistent_state(state)
        .own_files_allowed
        .iter()
        .filter(|kept| kept.app == *app && valid_kept_open_path_bytes(&kept.place))
        .map(|kept| kept.place.clone())
        .collect()
}

/// Drops kept entries for sandboxed repository apps whose `(application_id,
/// sandbox_id)` no longer matches any app in the active catalog, so both a
/// removed app and a same-id app replaced from another repository start fresh.
pub(super) fn prune_removed_own_files_apps(state: &mut DesktopState) {
    let catalog = catalog_applications();
    let stale = persistent_state(state)
        .own_files_allowed
        .iter()
        .any(|kept| match &kept.app {
            ConfinedApplication::Sandboxed {
                application_id,
                sandbox_id,
            } => !catalog_matches_sandboxed(&catalog, application_id, sandbox_id),
            ConfinedApplication::Flatpak { .. } => false,
        });
    if !stale {
        return;
    }
    update_persistent_state(state, |persistent| {
        persistent.own_files_allowed.retain(|kept| match &kept.app {
            ConfinedApplication::Sandboxed {
                application_id,
                sandbox_id,
            } => catalog_matches_sandboxed(&catalog, application_id, sandbox_id),
            ConfinedApplication::Flatpak { .. } => true,
        });
    });
}

/// The name shown for a confined application on the Settings page.
pub(super) fn own_files_app_label(app: &ConfinedApplication) -> String {
    let name = match app {
        ConfinedApplication::Sandboxed {
            application_id,
            sandbox_id,
        } => catalog_applications()
            .iter()
            .find(|application| {
                application.id == *application_id
                    && application.repository.as_deref().is_some_and(|repository| {
                        seeddesk_core::app_sandbox_launch::sandbox_flatpak_app_id(
                            repository,
                            &application.id,
                        ) == *sandbox_id
                    })
            })
            .map_or_else(
                || application_id.clone(),
                |application| application.title.clone(),
            ),
        ConfinedApplication::Flatpak { application_id } => application_id.clone(),
    };
    let clean = seeddesk_ui::hidden_characters::on_one_line(&name);
    truncate_utf8(&clean, MAX_OWN_FILES_LABEL_BYTES)
}

const MAX_OWN_FILES_LABEL_BYTES: usize = 256;
const MAX_OWN_FILES_SHOWN_PLACE_BYTES: usize = 512;

fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let ellipsis = '…';
    let budget = max_bytes.saturating_sub(ellipsis.len_utf8());
    let mut end = 0;
    for (index, ch) in text.char_indices() {
        let next = index + ch.len_utf8();
        if next > budget {
            break;
        }
        end = next;
    }
    let mut out = String::with_capacity(end + ellipsis.len_utf8());
    out.push_str(&text[..end]);
    out.push(ellipsis);
    out
}

/// Stable 64-hex-digit opaque key naming one `(app, place)` kept entry so the
/// Settings page can forget it without sending raw path bytes back and forth
/// and every 64-entry listing fits comfortably inside the 64 KiB service limit.
pub(super) fn own_files_entry_key(app: &ConfinedApplication, place: &[u8]) -> String {
    let mut material = Vec::with_capacity(place.len() + 64);
    match app {
        ConfinedApplication::Sandboxed {
            application_id,
            sandbox_id,
        } => {
            material.extend_from_slice(b"sandboxed\0");
            material.extend_from_slice(application_id.as_bytes());
            material.push(0);
            material.extend_from_slice(sandbox_id.as_bytes());
            material.push(0);
        }
        ConfinedApplication::Flatpak { application_id } => {
            material.extend_from_slice(b"flatpak\0");
            material.extend_from_slice(application_id.as_bytes());
            material.push(0);
        }
    }
    material.extend_from_slice(place);
    seeddesk_core::digest::hex(seeddesk_core::digest::sha256(&material))
}

fn valid_entry_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

// ---------------------------------------------------------------- Settings IPC

#[derive(Debug, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum OwnFilesRequest {
    List {
        service: String,
        version: u32,
    },
    Forget {
        service: String,
        version: u32,
        key: String,
    },
}

#[derive(Debug, Serialize)]
#[serde(deny_unknown_fields)]
struct OwnFilesEntry {
    key: String,
    app_label: String,
    shown_place: String,
    write: bool,
}

#[derive(Debug, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum OwnFilesReply {
    OwnFiles {
        version: u32,
        entries: Vec<OwnFilesEntry>,
    },
    Unavailable {
        version: u32,
        code: &'static str,
    },
}

fn own_files_reply(request: u64, reply: &OwnFilesReply) -> DesktopAction {
    json_service_reply(request, reply)
}

fn own_files_unavailable(request: u64, code: &'static str) -> DesktopAction {
    own_files_reply(
        request,
        &OwnFilesReply::Unavailable {
            version: OWN_FILES_SERVICE_VERSION,
            code,
        },
    )
}

fn own_files_listing(state: &DesktopState) -> OwnFilesReply {
    let entries = persistent_state(state)
        .own_files_allowed
        .iter()
        .map(|kept| OwnFilesEntry {
            key: own_files_entry_key(&kept.app, &kept.place),
            app_label: own_files_app_label(&kept.app),
            shown_place: truncate_utf8(
                &OpenPathLinkQuestion::shown_path(&kept.place),
                MAX_OWN_FILES_SHOWN_PLACE_BYTES,
            ),
            write: kept.write,
        })
        .collect();
    OwnFilesReply::OwnFiles {
        version: OWN_FILES_SERVICE_VERSION,
        entries,
    }
}

/// Answers Settings' "Access to SeedDesk's files" page (`list` and `forget`).
pub(super) fn handle_own_files_service_request(
    state: &mut DesktopState,
    request: u64,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let Ok(call) = serde_json::from_slice::<OwnFilesRequest>(body) else {
        return own_files_unavailable(request, "mismatch");
    };
    let (service, version) = match &call {
        OwnFilesRequest::List { service, version }
        | OwnFilesRequest::Forget {
            service, version, ..
        } => (service.as_str(), *version),
    };
    if descriptor || service != OWN_FILES_SERVICE || version != OWN_FILES_SERVICE_VERSION {
        return own_files_unavailable(request, "mismatch");
    }
    match call {
        OwnFilesRequest::List { .. } => {}
        OwnFilesRequest::Forget { key, .. } => {
            if !valid_entry_key(&key) {
                return own_files_unavailable(request, "invalid_entry");
            }
            let exists = persistent_state(state)
                .own_files_allowed
                .iter()
                .any(|entry| own_files_entry_key(&entry.app, &entry.place) == key);
            if exists {
                update_persistent_state(state, |persistent| {
                    persistent
                        .own_files_allowed
                        .retain(|entry| own_files_entry_key(&entry.app, &entry.place) != key);
                });
            }
        }
    }
    own_files_reply(request, &own_files_listing(state))
}
