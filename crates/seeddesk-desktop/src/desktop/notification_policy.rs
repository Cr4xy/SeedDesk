//! Application notification choices are presentation policy, never action authority.
use super::*;
use seeddesk_core::desktop_protocol::PersistentWriteId;

const PAGE_SIZE: usize = 12;
const MAX_LIVE_SOURCES: usize = 128;
const MAX_METADATA_BYTES: usize = 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum NotificationMode {
    #[default]
    Alert,
    #[serde(rename = "history")]
    HistoryOnly,
    Off,
}

pub(super) fn valid_notification_source(source: &str) -> bool {
    source.len() <= 256
        && !source.chars().any(char::is_control)
        && source.split_once(':').is_some_and(|(namespace, id)| {
            matches!(namespace, "catalog" | "desktop") && !id.is_empty()
        })
}

/// Source selection policy only. Neither a registered-looking ID nor a generic
/// launch context proves catalog membership, caller identity or action rights.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NotificationSourceKind {
    Unknown,
    DesktopContext,
    Registered,
}

pub(super) fn notification_source_kind(application: &str) -> NotificationSourceKind {
    match application {
        "Unknown application" => NotificationSourceKind::Unknown,
        DESKTOP_ENTRY_APPLICATION_ID
        | DESKTOP_ENTRY_DBUS_APPLICATION_ID
        | DESKTOP_ENTRY_DBUS_PAYLOAD_APPLICATION_ID
        | AUTOSTART_APPLICATION_ID
        | FILE_OPENER_APPLICATION_ID
        | SEEDTERM_APPLICATION_ID => NotificationSourceKind::DesktopContext,
        _ => NotificationSourceKind::Registered,
    }
}

pub(super) fn deserialize_notification_preferences<'de, D>(
    deserializer: D,
) -> std::result::Result<BTreeMap<String, NotificationMode>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let mut preferences = BTreeMap::<String, NotificationMode>::deserialize(deserializer)?;
    if preferences
        .keys()
        .any(|source| !valid_notification_source(source))
    {
        return Err(serde::de::Error::custom(
            "invalid notification source identity",
        ));
    }
    preferences.retain(|_, mode| *mode != NotificationMode::Alert);
    Ok(preferences)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NotificationProvenance {
    key: notifications::NotificationKey,
    source: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LiveNotificationSource {
    instance: DesktopApplicationInstance,
    source: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NotificationChoices {
    preferences: BTreeMap<String, NotificationMode>,
    do_not_disturb: bool,
}
impl NotificationChoices {
    fn of(persistent: &PersistentState) -> Self {
        Self {
            preferences: persistent.notification_preferences.clone(),
            do_not_disturb: persistent.do_not_disturb,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NotificationSave {
    request: PersistentWriteId,
    expected: NotificationChoices,
}

/// Stored outside strict notification records so older generations preserve it across rollbacks.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct NotificationPolicyState(Rc<NotificationPolicyData>);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct NotificationPolicyData {
    provenance: Vec<NotificationProvenance>,
    live: Vec<LiveNotificationSource>,
    latest: Option<NotificationSave>,
    unsaved: bool,
    error: Option<NotificationPolicyError>,
}

impl std::ops::Deref for NotificationPolicyState {
    type Target = NotificationPolicyData;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl std::ops::DerefMut for NotificationPolicyState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        Rc::make_mut(&mut self.0)
    }
}

fn valid_instance(instance: DesktopApplicationInstance) -> bool {
    match instance {
        DesktopApplicationInstance::Launch { serial } => serial != 0,
        DesktopApplicationInstance::Process { pid, start_ticks } => pid != 0 && start_ticks != 0,
    }
}

pub(super) fn notification_source_for_key<'a>(
    generation: &'a GenerationState,
    key: &notifications::NotificationKey,
) -> Option<&'a str> {
    generation
        .notification_policy
        .provenance
        .iter()
        .find(|entry| &entry.key == key)
        .map(|entry| entry.source.as_str())
}

pub(super) fn validate_notification_policy(generation: &GenerationState) -> Result<()> {
    let policy = &generation.notification_policy;
    let mut keys = BTreeSet::new();
    let mut instances = BTreeSet::new();
    if policy.provenance.len() > MAX_NOTIFICATION_HISTORY
        || policy.live.len() > MAX_LIVE_SOURCES
        || policy.provenance.iter().any(|entry| {
            !valid_notification_source(&entry.source)
                || !keys.insert(&entry.key)
                || !generation.notifications.items.iter().any(|record| {
                    record.application_owned()
                        && record.notification.is_valid()
                        && record.origin.valid_for(&record.notification)
                        && record.notification.key == entry.key
                })
        })
        || policy.live.iter().any(|entry| {
            !valid_notification_source(&entry.source)
                || !valid_instance(entry.instance)
                || !instances.insert(entry.instance)
        })
        || policy.error.as_ref().is_some_and(|error| !error.valid())
        || policy.latest.as_ref().is_some_and(|save| {
            !policy.unsaved
                || save.expected.preferences.iter().any(|(source, mode)| {
                    !valid_notification_source(source) || *mode == NotificationMode::Alert
                })
                || serde_json::to_vec(&save.expected).map_or(true, |encoded| {
                    encoded.len() > seeddesk_core::desktop_protocol::MAX_PERSISTENT_STATE_BYTES
                })
        })
    {
        bail!("notification policy exceeds its bounds or has invalid provenance");
    }
    Ok(())
}

pub(super) fn prune_notification_provenance(generation: &mut GenerationState) {
    if generation.notification_policy.provenance.is_empty() {
        return;
    }
    let retained = generation
        .notifications
        .items
        .iter()
        .filter(|record| record.application_owned())
        .map(|record| &record.notification.key)
        .collect::<BTreeSet<_>>();
    if generation
        .notification_policy
        .provenance
        .iter()
        .any(|entry| !retained.contains(&entry.key))
    {
        generation
            .notification_policy
            .provenance
            .retain(|entry| retained.contains(&entry.key));
    }
}

pub(super) fn notification_application_exited(
    state: &mut DesktopState,
    instance: DesktopApplicationInstance,
) {
    update_generation_state(state, |generation| {
        if generation
            .notification_policy
            .live
            .iter()
            .any(|entry| entry.instance == instance)
        {
            generation
                .notification_policy
                .live
                .retain(|entry| entry.instance != instance);
        }
    });
}

/// The broker authenticated the launch and supplied its generation-declared
/// context. No application payload, bus label, executable or surface claim is
/// consulted. Generic launch families without a verified desktop ID stay unknown.
pub(super) fn authenticated_notification_source(
    application: &str,
    instance: DesktopApplicationInstance,
    origin: &DesktopServiceOrigin,
) -> Option<String> {
    if !origin.is_bounded()
        || !matches!(instance, DesktopApplicationInstance::Launch { serial } if serial != 0)
    {
        return None;
    }
    let source = match notification_source_kind(application) {
        NotificationSourceKind::Unknown => return None,
        NotificationSourceKind::DesktopContext => format!(
            "desktop:{}",
            origin.service_context.get("desktop_application")?
        ),
        NotificationSourceKind::Registered => {
            if !catalog_applications()
                .iter()
                .any(|entry| entry.id == application)
            {
                return None;
            }
            format!("catalog:{application}")
        }
    };
    valid_notification_source(&source).then_some(source)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_notification_source_service(
    state: &mut DesktopState,
    request: u64,
    source: DesktopServiceRequestSource,
    application: &str,
    instance: DesktopApplicationInstance,
    origin: &DesktopServiceOrigin,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        service: String,
        version: u32,
    }
    let valid = source == DesktopServiceRequestSource::ActiveDesktop
        && decode_service_call::<Request>(body, descriptor, |call| {
            call.service == "notification_source" && call.version == 1
        })
        .is_some();
    if !valid {
        return DesktopAction::AnswerDesktopServiceRequest {
            request,
            body: br#"{"error":"The notification source request was refused."}"#.to_vec(),
        };
    }
    let identity = authenticated_notification_source(application, instance, origin).or_else(|| {
        // The broker retains a launched entry when current catalog metadata
        // disappears. A remembered exact catalog identity remains a policy
        // key for that authenticated launch, without guessing new identities.
        if !origin.is_bounded()
            || !matches!(instance, DesktopApplicationInstance::Launch { serial } if serial != 0)
            || notification_source_kind(application) != NotificationSourceKind::Registered
        {
            return None;
        }
        let source = format!("catalog:{application}");
        if !valid_notification_source(&source) {
            return None;
        }
        (persistent_state(state)
            .notification_preferences
            .contains_key(&source)
            || generation_state(state)
                .notification_policy
                .live
                .iter()
                .any(|entry| entry.instance == instance && entry.source == source))
        .then_some(source)
    });
    if let Some(identity) = &identity {
        update_generation_state(state, |generation| {
            if !generation
                .notification_policy
                .live
                .iter()
                .any(|entry| entry.instance == instance && entry.source == *identity)
            {
                let live = &mut generation.notification_policy.live;
                live.retain(|entry| entry.instance != instance);
                if live.len() == MAX_LIVE_SOURCES {
                    live.remove(0);
                }
                live.push(LiveNotificationSource {
                    instance,
                    source: identity.clone(),
                });
            }
        });
    }
    json_service_reply(request, serde_json::json!({"version":1, "source":identity}))
}

/// The parent commits retained portal metadata only when presentation retained
/// the new revision. Only legacy transport IDs may need an explicit close.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct PortalPresentationOutcome {
    pub(super) retained: bool,
    pub(super) retired: Vec<notifications::NotificationKey>,
}

/// Apply presentation policy to parent-admitted portal content. The caller
/// authenticates the source/scope, allocates the synthetic key and revision,
/// and owns the retained-metadata transaction. This grants no action, token,
/// identity or launch authority; the four actions are explicit buttons only.
#[allow(clippy::too_many_arguments)]
pub(super) fn accept_portal_notification(
    generation: &mut GenerationState,
    persistent: &PersistentState,
    notification: notifications::PublishedNotification,
    revision: u64,
    source: String,
    output: usize,
    popup_suppressed: bool,
) -> Result<PortalPresentationOutcome> {
    let origin = NotificationOrigin::Portal { revision };
    if !valid_notification_source(&source)
        || !notification.is_valid()
        || !origin.valid_for(&notification)
    {
        bail!("invalid portal notification presentation or source");
    }
    if generation.notifications.items.iter().any(|record| {
        record.notification.key == notification.key && !origin.replaces(&record.origin)
    }) {
        bail!("portal notification collides with another origin or revision");
    }
    let mode = persistent
        .notification_preferences
        .get(&source)
        .copied()
        .unwrap_or_default();
    let key = notification.key.clone();
    if mode == NotificationMode::Off {
        // Keep the previous display history, never the suppressed replacement.
        // No portal ID is sent to the legacy notification transport.
        if let Some(index) =
            generation.notifications.items.iter().position(|record| {
                record.notification.key == key && (record.active || record.unread)
            })
        {
            let record = &mut generation.notifications.items[index];
            record.active = false;
            record.unread = false;
        }
        if generation.notifications.popups.contains(&key) {
            generation
                .notifications
                .popups
                .retain(|popup| *popup != key);
        }
        return Ok(PortalPresentationOutcome {
            retained: false,
            retired: Vec::new(),
        });
    }
    // History-only replacement also withdraws any previous popup at this key.
    // accept_owned preserves the shared archive's unread/center/cue behavior.
    let retired = generation.notifications.accept_owned(
        (notification, origin),
        output,
        generation.clock,
        popup_suppressed,
        persistent.do_not_disturb || mode == NotificationMode::HistoryOnly,
        generation.notification_center.is_some(),
    );
    set_notification_provenance(generation, key, Some(source));
    // The central state update prunes once after this bounded event batch.
    Ok(PortalPresentationOutcome {
        retained: true,
        retired,
    })
}

/// A parent-authenticated withdrawal acts only on the exact owned revision.
/// Keep unread history just as a legacy application withdrawal does.
pub(super) fn withdraw_portal_notification(
    generation: &mut GenerationState,
    key: &notifications::NotificationKey,
    revision: u64,
) {
    let Some(index) = generation.notifications.items.iter().position(|record| {
        record.notification.key == *key
            && record.origin == (NotificationOrigin::Portal { revision })
            && revision != 0
    }) else {
        return;
    };
    if generation.notifications.items[index].active {
        generation.notifications.items[index].active = false;
    }
    if generation.notifications.popups.contains(key) {
        generation.notifications.popups.retain(|popup| popup != key);
    }
}

fn set_notification_provenance(
    generation: &mut GenerationState,
    key: notifications::NotificationKey,
    source: Option<String>,
) {
    let previous = generation
        .notification_policy
        .provenance
        .iter()
        .find(|entry| entry.key == key)
        .map(|entry| entry.source.as_str());
    if previous != source.as_deref() {
        generation
            .notification_policy
            .provenance
            .retain(|entry| entry.key != key);
        if let Some(source) = source {
            generation
                .notification_policy
                .provenance
                .push(NotificationProvenance { key, source });
        }
    }
}

/// Apply current choices to one authenticated transport event. Action routing
/// continues to use NotificationOrigin, and a transport collision can never
/// retire a trusted shell/device record.
pub(super) fn accept_application_notification(
    generation: &mut GenerationState,
    persistent: &PersistentState,
    event: notifications::NotificationEvent,
    source: Option<String>,
    output: usize,
    popup_suppressed: bool,
) -> Vec<notifications::NotificationKey> {
    let source = source.filter(|source| valid_notification_source(source));
    let mut provenance = None;
    if let notifications::NotificationEvent::Notify { notification, .. } = &event {
        if !notification.is_valid()
            || generation
                .notifications
                .items
                .iter()
                .any(|record| record.notification.key == notification.key && !record.external())
        {
            return Vec::new();
        }
        let mode = source
            .as_ref()
            .and_then(|source| persistent.notification_preferences.get(source))
            .copied()
            .unwrap_or_default();
        if mode == NotificationMode::Off {
            if let Some(record) = generation
                .notifications
                .items
                .iter_mut()
                .find(|record| record.notification.key == notification.key)
            {
                record.active = false;
                record.unread = false;
            }
            generation
                .notifications
                .popups
                .retain(|key| *key != notification.key);
            return vec![notification.key.clone()];
        }
        if mode == NotificationMode::HistoryOnly {
            generation
                .notifications
                .popups
                .retain(|key| *key != notification.key);
        }
        provenance = Some((notification.key.clone(), source.clone()));
    }
    let history_only = source
        .as_ref()
        .and_then(|source| persistent.notification_preferences.get(source))
        == Some(&NotificationMode::HistoryOnly);
    let retired = generation.notifications.accept(
        event,
        output,
        generation.clock,
        popup_suppressed,
        persistent.do_not_disturb || history_only,
        generation.notification_center.is_some(),
    );
    if let Some((key, source)) = provenance {
        set_notification_provenance(generation, key, source);
    }
    // The central state update prunes once after this bounded event batch.
    retired
}

/// Setting History removes existing popups; Off also closes active IDs and
/// marks retained history read. Alert never replays anything.
fn apply_notification_choices(
    generation: &mut GenerationState,
    persistent: &PersistentState,
) -> Vec<notifications::NotificationKey> {
    let mut muted = BTreeSet::new();
    let mut off = BTreeSet::new();
    let mut retired = Vec::new();
    for entry in &generation.notification_policy.provenance {
        let mode = persistent
            .notification_preferences
            .get(&entry.source)
            .copied()
            .unwrap_or_default();
        if mode != NotificationMode::Alert && generation.notifications.popups.contains(&entry.key) {
            muted.insert(entry.key.clone());
        }
        if mode == NotificationMode::Off {
            if let Some(record) =
                generation.notifications.items.iter().find(|record| {
                    record.notification.key == entry.key && record.application_owned()
                })
            {
                if record.active && record.external() {
                    retired.push(entry.key.clone());
                }
                if record.active || record.unread {
                    off.insert(entry.key.clone());
                }
            }
        }
    }
    if persistent.do_not_disturb {
        muted.extend(
            generation
                .notifications
                .popups
                .iter()
                .filter(|key| {
                    generation.notifications.items.iter().any(|record| {
                        record.application_owned() && record.notification.key == **key
                    })
                })
                .cloned(),
        );
    }
    // No copy of the shared archive on an ordinary pointer/clock settle.
    // At most 32 provenance entries and three popup keys are inspected.
    if generation
        .notifications
        .popups
        .iter()
        .any(|key| muted.contains(key))
    {
        generation
            .notifications
            .popups
            .retain(|key| !muted.contains(key));
    }
    if !off.is_empty() {
        for record in &mut generation.notifications.items {
            if off.contains(&record.notification.key) {
                record.active = false;
                record.unread = false;
            }
        }
    }
    retired
}

pub(super) fn settle_notification_policy(state: &mut DesktopState) {
    let persistent = persistent_state(state);
    let mut retired = Vec::new();
    update_generation_state(state, |generation| {
        retired = apply_notification_choices(generation, &persistent);
        invalidate_notification_authority(generation);
    });
    for key in retired {
        notifications::retire(&key);
    }
}

pub(super) fn notification_preferences_unsaved(state: &DesktopState) -> bool {
    generation_state(state).notification_policy.unsaved
}

pub(super) fn save_notification_preferences(state: &mut DesktopState) -> DesktopAction {
    let read_error = generation_state(state).preferences_read_error.clone();
    if let Some(error) = read_error {
        update_generation_state(state, |generation| {
            let policy = &mut generation.notification_policy;
            policy.latest = None;
            policy.unsaved = true;
            policy.error = Some(NotificationPolicyError::read(&error));
        });
        return DesktopAction::None;
    }
    let request = PersistentWriteId::allocate();
    let expected = NotificationChoices::of(&persistent_state(state));
    update_generation_state(state, |generation| {
        let policy = &mut generation.notification_policy;
        policy.latest = Some(NotificationSave { request, expected });
        policy.unsaved = true;
        policy.error = None;
    });
    DesktopAction::SavePersistentState {
        request: Some(request),
    }
}

/// Prepare outstanding unsaved notification choices for the untagged
/// preference recovery write emitted alongside `FinishPersistentStateRead`.
pub(super) fn save_recovered_notification_preferences(state: &mut DesktopState) -> DesktopAction {
    update_generation_state(state, |generation| {
        let policy = &mut generation.notification_policy;
        policy.latest = None;
        policy.unsaved = true;
        policy.error = None;
    });
    DesktopAction::SavePersistentState { request: None }
}

pub(super) fn notification_preferences_saved(
    state: &mut DesktopState,
    request: Option<PersistentWriteId>,
    saved: &serde_json::Value,
    error: Option<&str>,
) {
    let Ok(saved) = serde_json::from_value::<PersistentState>(saved.clone()) else {
        return;
    };
    let choices = NotificationChoices::of(&saved);
    let policy = &generation_state(state).notification_policy;
    let matches = if let Some(latest) = &policy.latest {
        request == Some(latest.request) && choices == latest.expected
    } else {
        // The notification-center's older generations and recovery write
        // untagged saves. They may acknowledge only the current choices.
        request.is_none() && policy.unsaved
    };
    if !matches || choices != NotificationChoices::of(&persistent_state(state)) {
        return;
    }
    update_generation_state(state, |generation| {
        let policy = &mut generation.notification_policy;
        policy.latest = None;
        policy.unsaved = error.is_some();
        policy.error = error.map(NotificationPolicyError::save);
    });
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum PreferencesRequest {
    Query {
        service: String,
        version: u32,
        offset: usize,
    },
    Set {
        service: String,
        version: u32,
        offset: usize,
        source: String,
        mode: NotificationMode,
    },
    SetDnd {
        service: String,
        version: u32,
        offset: usize,
        enabled: bool,
    },
    Retry {
        service: String,
        version: u32,
        offset: usize,
    },
}
impl PreferencesRequest {
    fn envelope(&self) -> (&str, u32, usize) {
        match self {
            Self::Query {
                service,
                version,
                offset,
            }
            | Self::Set {
                service,
                version,
                offset,
                ..
            }
            | Self::SetDnd {
                service,
                version,
                offset,
                ..
            }
            | Self::Retry {
                service,
                version,
                offset,
            } => (service, *version, *offset),
        }
    }
}

#[derive(Serialize)]
struct PreferencesRow {
    source: String,
    label: String,
    icon: Option<String>,
    mode: NotificationMode,
    available: bool,
}
#[derive(Serialize)]
struct PreferencesReply {
    version: u32,
    rows: Vec<PreferencesRow>,
    offset: usize,
    next: Option<usize>,
    do_not_disturb: bool,
    saving: bool,
    unsaved: bool,
    error: Option<String>,
    unclassified: usize,
}

fn preference_sources(state: &DesktopState) -> BTreeSet<String> {
    let persistent = persistent_state(state);
    let generation = generation_state(state);
    let mut sources = persistent
        .notification_preferences
        .keys()
        .cloned()
        .collect::<BTreeSet<_>>();
    sources.extend(
        generation
            .notification_policy
            .live
            .iter()
            .map(|entry| entry.source.clone()),
    );
    sources.extend(
        generation
            .notification_policy
            .provenance
            .iter()
            .filter(|entry| {
                generation.notifications.items.iter().any(|record| {
                    record.application_owned() && record.notification.key == entry.key
                })
            })
            .map(|entry| entry.source.clone()),
    );
    sources.extend(
        catalog_applications()
            .iter()
            .filter(|entry| {
                !matches!(
                    entry.id.as_str(),
                    DESKTOP_ENTRY_APPLICATION_ID
                        | DESKTOP_ENTRY_DBUS_APPLICATION_ID
                        | DESKTOP_ENTRY_DBUS_PAYLOAD_APPLICATION_ID
                        | AUTOSTART_APPLICATION_ID
                        | FILE_OPENER_APPLICATION_ID
                        | SEEDTERM_APPLICATION_ID
                )
            })
            .map(|entry| format!("catalog:{}", entry.id))
            .filter(|source| valid_notification_source(source)),
    );
    sources
}

fn native_notification_icon(application: &CatalogApplication) -> Option<String> {
    use std::fmt::Write;
    let picture = mark_picture(&catalog_window_mark(application), 16)?;
    let mut pixels = [0_u8; 16 * 16 * 4];
    let edge = i32::try_from(picture.size).ok()?.min(16);
    let padding = (16 - edge) / 2;
    for (rectangle, color) in &picture.runs {
        for y in rectangle.y.max(0)..rectangle.bottom().min(edge) {
            for x in rectangle.x.max(0)..rectangle.right().min(edge) {
                let offset = ((y + padding) as usize * 16 + (x + padding) as usize) * 4;
                pixels[offset..offset + 4].copy_from_slice(color);
            }
        }
    }
    let mut encoded = String::with_capacity(7 + pixels.len() * 2);
    encoded.push_str("rgba16:");
    for byte in pixels {
        write!(&mut encoded, "{byte:02x}").expect("write thumbnail");
    }
    Some(encoded)
}

fn preferences_reply(
    state: &DesktopState,
    request: u64,
    offset: usize,
    error: Option<NotificationFailure>,
) -> DesktopAction {
    let generation = generation_state(state);
    let persistent = persistent_state(state);
    let policy = &generation.notification_policy;
    let locked = generation.locked();
    let sources = if locked {
        BTreeSet::new()
    } else {
        preference_sources(state)
    };
    let offset = offset.min(sources.len());
    let catalog = catalog_applications();
    let rows = sources
        .iter()
        .skip(offset)
        .take(PAGE_SIZE)
        .map(|source| {
            let (namespace, id) = source.split_once(':').expect("validated source");
            let (label, icon, available) = if namespace == "catalog" {
                catalog.iter().find(|entry| entry.id == id).map_or_else(
                    || (id.to_owned(), None, false),
                    |entry| {
                        (
                            entry
                                .display_title(persistent.locale.language.tag())
                                .to_owned(),
                            native_notification_icon(entry),
                            true,
                        )
                    },
                )
            } else {
                let described = program::describe(id);
                (
                    described.name.clone(),
                    described.icon_names.first().cloned(),
                    described.named,
                )
            };
            PreferencesRow {
                source: source.clone(),
                label: {
                    let label = bounded_notification_text(&label, MAX_METADATA_BYTES);
                    if label.is_empty() {
                        id.to_owned()
                    } else {
                        label
                    }
                },
                icon: icon
                    .map(|icon| bounded_notification_text(&icon, 4096))
                    .filter(|icon| !icon.is_empty()),
                mode: persistent
                    .notification_preferences
                    .get(source)
                    .copied()
                    .unwrap_or_default(),
                available,
            }
        })
        .collect::<Vec<_>>();
    let end = offset + rows.len();
    let reply = PreferencesReply {
        version: 1,
        rows,
        offset,
        next: (end < sources.len()).then_some(end),
        do_not_disturb: !locked && persistent.do_not_disturb,
        saving: !locked && policy.latest.is_some(),
        unsaved: !locked && policy.unsaved,
        error: error
            .map(|failure| {
                NotificationPolicyError::Owned(failure).render_in(persistent.locale.language)
            })
            .or_else(|| {
                if locked {
                    None
                } else {
                    policy
                        .error
                        .as_ref()
                        .map(|error| error.render_in(persistent.locale.language))
                        .or_else(|| {
                            generation.preferences_read_error.as_ref().map(|error| {
                                NotificationPolicyError::read(error)
                                    .render_in(persistent.locale.language)
                            })
                        })
                }
            }),
        unclassified: if locked {
            0
        } else {
            generation
                .notifications
                .items
                .iter()
                .filter(|record| {
                    record.application_owned()
                        && !policy
                            .provenance
                            .iter()
                            .any(|entry| entry.key == record.notification.key)
                })
                .count()
        },
    };
    encode_notification_preferences_reply(request, reply, sources.len())
}

fn encode_notification_preferences_reply(
    request: u64,
    mut reply: PreferencesReply,
    total: usize,
) -> DesktopAction {
    // Count the actual JSON, including escapes, rather than summing text bounds.
    // Even the largest single row plus an error fits; shortening the page
    // preserves its source order and the exact continuation offset.
    loop {
        let body = serde_json::to_vec(&reply).expect("notification preferences reply");
        if body.len() < seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES {
            return DesktopAction::AnswerDesktopServiceRequest { request, body };
        }
        if reply.rows.pop().is_none() {
            reply.error = Some(
                "Notification choices could not be displayed. Close and reopen Settings.".into(),
            );
        }
        let end = reply.offset + reply.rows.len();
        reply.next = (end < total).then_some(end);
    }
}

pub(super) fn refuse_notification_preferences(request: u64) -> DesktopAction {
    let reply = PreferencesReply {
        version: 1,
        rows: Vec::new(),
        offset: 0,
        next: None,
        do_not_disturb: false,
        saving: false,
        unsaved: false,
        error: Some(NotificationPolicyError::Owned(NotificationFailure::SettingsOnly).render()),
        unclassified: 0,
    };
    json_service_reply(request, reply)
}

fn notification_edits_blocked(state: &DesktopState) -> bool {
    let generation = generation_state(state);
    generation.locked()
        || generation.authentication.is_some()
        || generation.snip.is_some()
        || generation.widget_picker.is_some()
        || generation.portal_picker.is_some()
        || generation.portal_file_chooser.is_some()
        || generation.portal_print.is_some()
        || generation.shutdown.is_some()
        || display_confirmation_visible(state)
}

/// Called only for the broker-authenticated Settings application. The dispatcher
/// refuses the same service from every other source before reaching this entry.
pub(super) fn handle_notification_preferences_service(
    state: &mut DesktopState,
    request: u64,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let Ok(call) = serde_json::from_slice::<PreferencesRequest>(body) else {
        return preferences_reply(state, request, 0, Some(NotificationFailure::InvalidRequest));
    };
    let (service, version, offset) = call.envelope();
    if descriptor || service != "notification_preferences" || version != 1 {
        return preferences_reply(
            state,
            request,
            offset,
            Some(NotificationFailure::InvalidRequest),
        );
    }
    if !matches!(call, PreferencesRequest::Query { .. }) && notification_edits_blocked(state) {
        return preferences_reply(
            state,
            request,
            offset,
            Some(NotificationFailure::EditsBlocked),
        );
    }
    let mut save = DesktopAction::None;
    match call {
        PreferencesRequest::Query { .. } => {}
        PreferencesRequest::Set { source, mode, .. } => {
            if !valid_notification_source(&source) || !preference_sources(state).contains(&source) {
                return preferences_reply(
                    state,
                    request,
                    offset,
                    Some(NotificationFailure::MissingSource),
                );
            }
            let before = owned_persistent_state(state);
            let mut after = before.clone();
            if mode == NotificationMode::Alert {
                after.notification_preferences.remove(&source);
            } else {
                after.notification_preferences.insert(source, mode);
            }
            if after != before {
                if !persistent_state_fits(&after) {
                    return preferences_reply(
                        state,
                        request,
                        offset,
                        Some(NotificationFailure::Capacity),
                    );
                }
                write_persistent_state(state, after);
                settle_notification_policy(state);
                save = save_notification_preferences(state);
            }
        }
        PreferencesRequest::SetDnd { enabled, .. } => {
            save = set_notification_do_not_disturb(state, enabled);
        }
        PreferencesRequest::Retry { .. } => {
            if generation_state(state).preferences_read_error.is_some() {
                save = DesktopAction::RetryPersistentStateRead;
            } else if generation_state(state).notification_policy.unsaved {
                save = save_notification_preferences(state);
            }
        }
    }
    desktop_actions([save, preferences_reply(state, request, offset, None)])
}

pub(super) fn set_notification_do_not_disturb(
    state: &mut DesktopState,
    enabled: bool,
) -> DesktopAction {
    if persistent_state(state).do_not_disturb == enabled {
        return DesktopAction::None;
    }
    let mut persistent = owned_persistent_state(state);
    persistent.do_not_disturb = enabled;
    if !persistent_state_fits(&persistent) {
        update_generation_state(state, |generation| {
            generation.notification_policy.error = Some(NotificationPolicyError::Owned(
                NotificationFailure::Capacity,
            ))
        });
        return DesktopAction::None;
    }
    write_persistent_state(state, persistent);
    if enabled {
        // Preserve the center's existing transition: all current popups go.
        // Later trusted notices still use their producer's explicit DND rule.
        update_generation_state(state, |generation| {
            if !generation.notifications.popups.is_empty() {
                generation.notifications.popups.clear();
            }
        });
    }
    settle_notification_policy(state);
    save_notification_preferences(state)
}

#[cfg(test)]
#[path = "notification_policy_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "portal_notification_archive_tests.rs"]
mod portal_archive_tests;
