use super::*;

#[cfg(test)]
mod process_facts_tests {
    use super::*;

    #[test]
    fn bundle_lifetime_readiness_answers_for_the_real_catalog_without_the_event_loop() {
        let directory = tempfile::tempdir().unwrap();
        let catalog_path = directory.path().join("catalog");
        fs::create_dir(&catalog_path).unwrap();
        let catalog = File::open(&catalog_path).unwrap();
        let socket = directory.path().join("control");
        let listener = UnixListener::bind(&socket).unwrap();
        let uid = unsafe { libc::geteuid() };
        let worker = thread::spawn(move || {
            let (sender, _receiver) = channel::channel();
            // Version discovery, then the exact supported lifetime query.
            for _ in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                handle_generation_control_connection(stream, uid, &sender, Some(&catalog)).unwrap();
            }
        });
        let output = Command::new("python3")
            .args([
                "-B",
                "-c",
                r#"
import sys
from pathlib import Path
sys.path.insert(0, 'scripts')
from generation_bundle_cleanup import broker_supports_lifetimes
class Layout:
    def resolve(self, name):
        return Path(sys.argv[1] if name == 'GENERATION_CONTROL_PATH' else sys.argv[2])
broker_supports_lifetimes(Layout())
"#,
            ])
            .arg(&socket)
            .arg(&catalog_path)
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .unwrap();
        worker.join().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn process_facts_cross_the_authenticated_socket_without_dispatching_to_the_desktop() {
        use crate::process_facts::{self, ProcessObservation};
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("control");
        let listener = UnixListener::bind(&socket).unwrap();
        let uid = unsafe { libc::getuid() };
        // A process of our own with a short command line: the facts of this
        // test process itself carry no arguments whenever the runner named
        // more tests on its command line than the facts' bound allows.
        struct Subject(Child);
        impl Drop for Subject {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let subject = Subject(Command::new("/bin/sleep").arg("infinity").spawn().unwrap());
        let pid = subject.0.id();
        // Wait until exec populates /proc/{pid}/cmdline; spawn returns before argv is laid out.
        let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(60));
        while fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default()
            != b"/bin/sleep\x00infinity\x00"
        {
            assert!(
                !seeddesk_test_seal::hang_guard::passed(guard),
                "the subject never finished starting"
            );
            thread::yield_now();
        }
        let reference = process_facts::reference(&PathBuf::from(format!("/proc/{pid}")), pid)
            .unwrap()
            .unwrap();
        let worker = thread::spawn(move || {
            let (sender, _receiver) = channel::channel();
            let (stream, _) = listener.accept().unwrap();
            handle_generation_control_connection(stream, uid, &sender, None).unwrap();
        });
        let facts = process_facts::request(&socket, &[reference]).unwrap();
        worker.join().unwrap();
        assert!(matches!(
            facts[0].observation,
            ProcessObservation::Present {
                executable: Some(_),
                arguments: Some(_),
                ..
            }
        ));

        drop(fs::remove_file(&socket));
        let listener = UnixListener::bind(&socket).unwrap();
        let worker = thread::spawn(move || {
            let (sender, _receiver) = channel::channel();
            let (stream, _) = listener.accept().unwrap();
            assert!(handle_generation_control_connection(
                stream,
                uid.wrapping_add(1),
                &sender,
                None
            )
            .is_err());
        });
        assert!(process_facts::request(&socket, &[reference]).is_err());
        worker.join().unwrap();
        drop(subject);
    }
}

#[derive(Deserialize)]
pub(super) struct GenerationControlRequest {
    pub(super) version: u32,
    // Omit outer deny_unknown_fields (incompatible with serde flatten); inner enum stays strict.
    #[serde(flatten)]
    pub(super) command: GenerationControlCommand,
}

fn unique_control_map<'de, D, V>(decoder: D) -> std::result::Result<BTreeMap<String, V>, D::Error>
where
    D: serde::Deserializer<'de>,
    V: Deserialize<'de>,
{
    struct Unique<V>(std::marker::PhantomData<V>);
    impl<'de, V: Deserialize<'de>> serde::de::Visitor<'de> for Unique<V> {
        type Value = BTreeMap<String, V>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a map with each identity once")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut entries = BTreeMap::new();
            while let Some((key, value)) = map.next_entry::<String, V>()? {
                if entries.insert(key, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate control identity"));
                }
            }
            Ok(entries)
        }
    }
    decoder.deserialize_map(Unique(std::marker::PhantomData))
}

fn unique_control_set<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> std::result::Result<BTreeSet<String>, D::Error> {
    let values = Vec::<String>::deserialize(decoder)?;
    let mut ids = BTreeSet::new();
    for value in values {
        if !ids.insert(value) {
            return Err(serde::de::Error::custom("duplicate removed identity"));
        }
    }
    Ok(ids)
}

/// A preview may hide only the persistent identity its caller read.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ExpectedUserApplication {
    // A struct variant enforces deny_unknown_fields for this identity too.
    Absent {},
    Installed {
        build_id: String,
        build_inputs: Option<String>,
    },
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ExpectedActiveGeneration {
    candidate_id: String,
    build_id: String,
    activation_token: String,
}

enum ReloadPreparationStep {
    Wait,
    Abandon,
    StartWarmup,
    Finish,
}

/// A candidate ready for the reload's commit: warmed off the loop, or a
/// catalog-only change that keeps the standing worker and starts none.
enum PreparedCandidate {
    Cold(Box<CandidateSnapshot>),
    Warm(Box<WarmedCandidate>),
}

const STALE_REPOSITORY_OVERLAY: &str = "This version's preview could not finish: another preview or a reload replaced the desktop before this chat's apps were applied. Press Try this version again to show it.";

impl ExpectedActiveGeneration {
    fn validate(&self) -> Result<()> {
        validate_candidate_id(&self.candidate_id)?;
        validate_build_identity(&self.build_id)?;
        validate_activation_token(&self.activation_token)
    }

    fn check(&self, active: &ActiveGenerationIdentity) -> Result<()> {
        ensure!(
            self.candidate_id == active.candidate_id
                && self.build_id == active.build_id
                && self.activation_token == active.activation_token,
            "{STALE_REPOSITORY_OVERLAY}"
        );
        Ok(())
    }
}

/// Composition changes only visibility; every persistent executable remains linked.
/// A preview's suppression and the person's list of asset repositories both
/// only hide entries.
fn lay_scoped_user_applications(
    generation: &RepositoryCatalog,
    entries: &BTreeMap<String, UserApplicationEntry>,
    manifest: &GenerationManifest,
    suppression: &BTreeMap<String, ExpectedUserApplication>,
    listing: &RepositoryListing,
) -> (RepositoryCatalog, LaidUserApplications) {
    let visible = entries
        .iter()
        .filter(|(id, entry)| !suppression.contains_key(*id) && !listing.withholds(entry))
        .map(|(id, entry)| (id.clone(), entry.clone()))
        .collect();
    lay_user_applications(generation, &visible, manifest, listing)
}

fn is_lower_hex_64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn publish_xwayland_updates(
    instances: &mut [XwaylandInstance],
    pass: Option<&super::application_x_server_waits::XServerPass>,
    event: &'static str,
    message: &'static str,
    mut publish: impl FnMut(&mut XwaylandInstance),
) {
    for instance in instances {
        if instance.xwm.is_none() {
            continue;
        }
        if pass.is_some_and(super::application_x_server_waits::XServerPass::exhausted) {
            warn!(
                event = event,
                display_number = instance.display_number,
                scale = instance.device_scale,
                error = "cumulative X server wait budget exhausted",
                "{message}"
            );
            continue;
        }
        publish(instance);
    }
}

impl ExpectedUserApplication {
    fn validate(&self) -> Result<()> {
        if let Self::Installed {
            build_id,
            build_inputs,
        } = self
        {
            validate_build_identity(build_id)?;
            if let Some(inputs) = build_inputs {
                ensure!(
                    is_lower_hex_64(inputs),
                    "invalid user application build-input identity"
                );
            }
        }
        Ok(())
    }

    fn matches(&self, entry: Option<&UserApplicationEntry>) -> bool {
        match (self, entry) {
            (Self::Absent {}, None) => true,
            (
                Self::Installed {
                    build_id,
                    build_inputs,
                },
                Some(entry),
            ) => *build_id == entry.build_id && *build_inputs == entry.build_inputs,
            _ => false,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum GenerationControlCommand {
    ActivateBundle {
        candidate_id: String,
    },
    ActivateApplications {
        preview_id: String,
        build_id: String,
        catalog: PathBuf,
        applications: BTreeMap<String, PathBuf>,
        removed: BTreeSet<String>,
    },
    /// Multi-build app preview: `catalogs` maps each build to its exact installed apps' catalog
    /// (each executable must match its listing catalog's build), while `build_id` identifies the
    /// whole preview. Committed atomically like `activate_applications`.
    ActivateApplicationBuilds {
        preview_id: String,
        build_id: String,
        catalogs: BTreeMap<String, PathBuf>,
        applications: BTreeMap<String, PathBuf>,
        removed: BTreeSet<String>,
    },
    ActivateScopedApplications {
        preview_id: String,
        build_id: String,
        #[serde(deserialize_with = "unique_control_map")]
        catalogs: BTreeMap<String, PathBuf>,
        #[serde(deserialize_with = "unique_control_map")]
        applications: BTreeMap<String, PathBuf>,
        #[serde(deserialize_with = "unique_control_set")]
        removed: BTreeSet<String>,
        #[serde(deserialize_with = "unique_control_map")]
        expected_user_applications: BTreeMap<String, ExpectedUserApplication>,
        expected_active_generation: Option<ExpectedActiveGeneration>,
    },
    ReplaceBundledApplications {
        request_id: String,
        build_id: String,
        applications: BTreeMap<String, PathBuf>,
    },
    /// Atomically updates the persistent user application layer for this and future sessions,
    /// returning the resulting layer. `catalog` must describe exactly `applications` (whose
    /// executables must match its build ID), while `removed` names entries to delete.
    UpdateUserApplications {
        catalog: Option<PathBuf>,
        applications: BTreeMap<String, PathBuf>,
        #[serde(default)]
        build_inputs: BTreeMap<String, String>,
        removed: BTreeSet<String>,
    },
    UserApplications {},
    /// Guardian confirmation for `seeddesk`: marks `current` asset-repo builds ready so their
    /// background halves may start, and reports `failed` rebuilds once to the person. Answers with
    /// the resulting layer.
    ConfirmUserApplications {
        seeddesk: String,
        /// Each confirmed entry's ID, with the build-input key of its build.
        current: BTreeMap<String, String>,
        failed: BTreeSet<String>,
    },
    /// Checks whether an exact bundled replacement (`request_id`, `build_id`, `applications`) still
    /// matches the active registry. Kept separate from `confirm_active` so callers cannot confirm a
    /// token against the wrong build or application set.
    ConfirmBundledApplications {
        request_id: String,
        build_id: String,
        applications: Vec<String>,
        activation_token: String,
    },
    ConfirmActive {
        candidate_id: String,
        activation_token: String,
    },
    ObserveDesktop {},
    UiInventory {},
    BrokerIdentity {},
    /// Background collection stays disabled beside a broker predating source leases.
    BundleLifetime {},
    DesktopContract {},
    /// Temporarily raises performance-recording frequency for a bounded window in the running
    /// session, since the startup env cadence requires restarting the session and losing the state
    /// causing a stutter.
    CapturePerformance {
        interval_seconds: u64,
        window_seconds: u64,
    },
    ProcessFacts {
        processes: Vec<crate::process_facts::ProcessReference>,
    },
    WindowSession {
        session: String,
        request: crate::window_access::WindowSessionCommand,
    },
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum GenerationControlResponse {
    BundleLifetime {
        version: u32,
        lifetime_version: u32,
        catalog_device: u64,
        catalog_inode: u64,
    },
    DesktopContract {
        version: u32,
        contract_key: seeddesk_core::desktop_contract::ContractKey,
    },
    ProcessFacts {
        version: u32,
        processes: Vec<crate::process_facts::ProcessFacts>,
    },
    WindowSession {
        version: u32,
        reply: crate::window_access::WindowSessionReply,
    },
    /// An app call's answer whose picture the connection thread still has
    /// to read and encode. It is turned into `WindowSession` there and is
    /// never written as it stands.
    #[serde(skip)]
    WindowSessionPicture {
        version: u32,
        reply: Box<crate::window_access::WindowSessionReply>,
        picture: super::service_app_calls::SealedPicture,
    },
    Activated {
        version: u32,
        candidate_id: String,
        build_id: String,
        activation_token: String,
    },
    Confirmed {
        version: u32,
        candidate_id: String,
        build_id: String,
        activation_token: String,
    },
    Identity {
        version: u32,
        build_id: String,
    },
    Observed {
        version: u32,
        observation: DesktopObservation,
    },
    Inventory {
        version: u32,
        inventory: UiInventory,
    },
    ApplicationsReplaced {
        version: u32,
        request_id: String,
        build_id: String,
        applications: Vec<String>,
        activation_token: String,
    },
    BundledApplicationsConfirmed {
        version: u32,
        request_id: String,
        build_id: String,
        applications: Vec<String>,
        activation_token: String,
    },
    UserApplications {
        version: u32,
        applications: Vec<UserApplicationSummary>,
    },
    PerformanceCapturing {
        version: u32,
        interval_seconds: u64,
        window_seconds: u64,
    },
    Rejected {
        version: u32,
        reason: String,
    },
}

impl GenerationControlResponse {
    fn rejected(reason: impl Into<String>) -> Self {
        Self::Rejected {
            version: GENERATION_CONTROL_VERSION,
            reason: reason.into(),
        }
    }
}

struct ControlledGenerationReload {
    candidate_id: String,
    response: mpsc::SyncSender<GenerationControlResponse>,
    lifecycle: Arc<AtomicU8>,
}

struct ControlledGenerationConfirmation {
    candidate_id: String,
    activation_token: String,
    response: mpsc::SyncSender<GenerationControlResponse>,
}

struct ControlledApplicationActivation {
    preview_id: String,
    build_id: String,
    /// Each build's catalog: one for `activate_applications`, named by the
    /// preview's own build.
    catalogs: BTreeMap<String, PathBuf>,
    applications: BTreeMap<String, PathBuf>,
    removed: BTreeSet<String>,
    expected_user_applications: BTreeMap<String, ExpectedUserApplication>,
    expected_active_generation: Option<ExpectedActiveGeneration>,
    response: ControlledReloadResponse,
}

struct ControlledBundledApplicationReplacement {
    request_id: String,
    build_id: String,
    applications: BTreeMap<String, PathBuf>,
    response: ControlledReloadResponse,
}

struct ControlledUserApplicationUpdate {
    catalog: Option<PathBuf>,
    applications: BTreeMap<String, PathBuf>,
    build_inputs: BTreeMap<String, String>,
    removed: BTreeSet<String>,
    response: ControlledReloadResponse,
}

enum PreparedApplicationRegistryInputs {
    DirectPreview {
        /// Every build's catalog together, under the preview's own build.
        catalog: RepositoryCatalog,
        sources: BundledApplicationSnapshot,
        /// The build each changed application answers.
        build_ids: BTreeMap<String, String>,
    },
    ExecutableReplacement {
        sources: BundledApplicationSnapshot,
    },
    UserApplications {
        /// The whole layer the change leaves.
        entries: BTreeMap<String, UserApplicationEntry>,
        /// The executables it installs, copied and probed; nothing when the
        /// change only removes entries.
        sources: Option<BundledApplicationSnapshot>,
        /// The layer written to its store beside the kept one.
        version: PreparedUserApplicationVersion,
    },
}

pub(super) struct ApplicationRegistryPreparationFinished {
    id: Uuid,
    result: Result<PreparedApplicationRegistryInputs>,
}

struct ControlledBundledApplicationConfirmation {
    request_id: String,
    build_id: String,
    applications: Vec<String>,
    activation_token: String,
    response: mpsc::SyncSender<GenerationControlResponse>,
}

struct ControlledDesktopObservation {
    response: mpsc::SyncSender<GenerationControlResponse>,
}

struct ControlledPerformanceCapture {
    window: crate::performance::CaptureWindow,
    response: mpsc::SyncSender<GenerationControlResponse>,
}

struct ControlledUiInventory {
    response: mpsc::SyncSender<GenerationControlResponse>,
    /// Weak counterpart to the connection thread's strong `Arc`: drops to zero if the reader
    /// cancels, disconnects, or is killed, releasing the single collection slot immediately.
    reader: Weak<()>,
}

enum GenerationControlMessage {
    WindowSession {
        session: String,
        request: crate::window_access::WindowSessionCommand,
        /// The files an app call passes, in order, already checked on the
        /// control connection's thread: the loop only hands them on.
        files: Vec<super::service_app_calls::PassedFile>,
        response: mpsc::SyncSender<GenerationControlResponse>,
    },
    Activate(ControlledGenerationReload),
    ActivateApplications(ControlledApplicationActivation),
    ReplaceBundledApplications(ControlledBundledApplicationReplacement),
    UpdateUserApplications(ControlledUserApplicationUpdate),
    UserApplications(mpsc::SyncSender<GenerationControlResponse>),
    ConfirmUserApplications {
        seeddesk: String,
        current: BTreeMap<String, String>,
        failed: BTreeSet<String>,
        response: mpsc::SyncSender<GenerationControlResponse>,
    },
    ApplicationRegistryPrepared(ApplicationRegistryPreparationFinished),
    ConfirmBundledApplications(ControlledBundledApplicationConfirmation),
    Confirm(ControlledGenerationConfirmation),
    Observe(ControlledDesktopObservation),
    CapturePerformance(ControlledPerformanceCapture),
    Inventory(ControlledUiInventory),
}

pub(super) struct GenerationControlConnectionPermit {
    active: Arc<AtomicUsize>,
}

impl Drop for GenerationControlConnectionPermit {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) fn acquire_generation_control_connection(
    active: &Arc<AtomicUsize>,
) -> Option<GenerationControlConnectionPermit> {
    active
        .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
            (count < MAX_GENERATION_CONTROL_CONNECTIONS).then_some(count + 1)
        })
        .ok()
        .map(|_| GenerationControlConnectionPermit {
            active: Arc::clone(active),
        })
}

pub(super) fn insert_generation_control_source(
    event_loop: &mut EventLoop<'static, Runtime>,
    socket_path: &Path,
    session_uid: u32,
    catalog: &File,
) -> Result<()> {
    let parent = socket_path
        .parent()
        .context("generation control socket has no parent")?;
    let parent_metadata = fs::symlink_metadata(parent).with_context(|| {
        format!(
            "generation control socket parent {} is missing",
            parent.display()
        )
    })?;
    if parent_metadata.file_type().is_symlink() || !parent_metadata.is_dir() {
        bail!(
            "generation control socket parent {} is not a real directory",
            parent.display()
        );
    }
    let listener = crate::unix_socket::bind_fresh(socket_path)
        .with_context(|| format!("bind generation control socket {}", socket_path.display()))?;
    fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600)).with_context(|| {
        format!(
            "restrict generation control socket {}",
            socket_path.display()
        )
    })?;
    crate::broker_credentials::assign_socket_owner(socket_path, session_uid).with_context(
        || {
            format!(
                "assign generation control socket {} to the desktop user",
                socket_path.display()
            )
        },
    )?;

    let sender = insert_generation_control_dispatcher(event_loop)?;
    let catalog = catalog.try_clone()?;

    thread::Builder::new()
        .name("seeddesk-generation-control".to_owned())
        .spawn(move || generation_control_server(listener, session_uid, sender, Arc::new(catalog)))
        .context("start generation control listener")?;
    info!(
        event = "generation_control_ready",
        path = %socket_path.display(),
        uid = session_uid
    );
    Ok(())
}

/// The live control endpoint and the headless endpoint enter the same loop
/// dispatcher. Transport authentication and parsing stay on the connection
/// thread; window authority and proof consumption stay on the broker thread.
fn insert_generation_control_dispatcher(
    event_loop: &mut EventLoop<'static, Runtime>,
) -> Result<channel::Sender<GenerationControlMessage>> {
    let (sender, source) = channel::channel::<GenerationControlMessage>();
    let preparation_sender = sender.clone();
    event_loop
        .handle()
        .insert_source(source, move |event, _, runtime| match event {
            ChannelEvent::Msg(GenerationControlMessage::WindowSession {
                session,
                request,
                files,
                response,
            }) => {
                runtime
                    .dispatch_window_session_request_with_files(&session, request, files, response);
            }
            ChannelEvent::Msg(GenerationControlMessage::Activate(request)) => {
                runtime.arm_generation_reload(
                    GenerationTarget::Candidate(request.candidate_id),
                    Some(ControlledReloadResponse {
                        sender: request.response,
                        lifecycle: request.lifecycle,
                    }),
                );
            }
            ChannelEvent::Msg(GenerationControlMessage::ActivateApplications(request)) => {
                let ControlledApplicationActivation {
                    preview_id,
                    build_id,
                    catalogs,
                    applications,
                    removed,
                    expected_user_applications,
                    expected_active_generation,
                    response,
                } = request;
                // Every path in this request was named by the controller, in
                // the machine's view of the filesystem rather than in whichever
                // launch's this thread is standing in.
                let catalogs = catalogs
                    .iter()
                    .map(|(build, path)| (build.clone(), runtime.as_the_machine_names_it(path)))
                    .collect::<BTreeMap<_, _>>();
                let applications = applications
                    .iter()
                    .map(|(id, path)| (id.clone(), runtime.as_the_machine_names_it(path)))
                    .collect::<BTreeMap<_, _>>();
                runtime.start_application_registry_preview(
                    ControlledApplicationActivation {
                        preview_id,
                        build_id,
                        catalogs,
                        applications,
                        removed,
                        expected_user_applications,
                        expected_active_generation,
                        response,
                    },
                    preparation_sender.clone(),
                );
            }
            ChannelEvent::Msg(GenerationControlMessage::ReplaceBundledApplications(request)) => {
                let ControlledBundledApplicationReplacement {
                    request_id,
                    build_id,
                    applications,
                    response,
                } = request;
                let applications = applications
                    .iter()
                    .map(|(id, path)| (id.clone(), runtime.as_the_machine_names_it(path)))
                    .collect::<BTreeMap<_, _>>();
                runtime.start_bundled_application_replacement(
                    request_id,
                    build_id,
                    applications,
                    response,
                    preparation_sender.clone(),
                );
            }
            ChannelEvent::Msg(GenerationControlMessage::UpdateUserApplications(request)) => {
                let ControlledUserApplicationUpdate {
                    catalog,
                    applications,
                    build_inputs,
                    removed,
                    response,
                } = request;
                let catalog = catalog.map(|catalog| runtime.as_the_machine_names_it(&catalog));
                let applications = applications
                    .iter()
                    .map(|(id, path)| (id.clone(), runtime.as_the_machine_names_it(path)))
                    .collect::<BTreeMap<_, _>>();
                runtime.start_user_application_update(
                    ControlledUserApplicationUpdate {
                        catalog,
                        applications,
                        build_inputs,
                        removed,
                        response,
                    },
                    preparation_sender.clone(),
                );
            }
            ChannelEvent::Msg(GenerationControlMessage::UserApplications(response)) => {
                let answer = match runtime.user_applications.store() {
                    Ok(_) => GenerationControlResponse::UserApplications {
                        version: GENERATION_CONTROL_VERSION,
                        applications: runtime
                            .user_applications
                            .summary(&runtime.application_registry, |id| {
                                runtime.repository_preview_suppression.contains_key(id)
                            }),
                    },
                    Err(error) => GenerationControlResponse::rejected(format!("{error:#}")),
                };
                let _ = response.send(answer);
            }
            ChannelEvent::Msg(GenerationControlMessage::ConfirmUserApplications {
                seeddesk,
                current,
                failed,
                response,
            }) => {
                let answer =
                    match runtime.confirm_user_application_builds(&seeddesk, &current, &failed) {
                        Ok(()) => GenerationControlResponse::UserApplications {
                            version: GENERATION_CONTROL_VERSION,
                            applications: runtime
                                .user_applications
                                .summary(&runtime.application_registry, |id| {
                                    runtime.repository_preview_suppression.contains_key(id)
                                }),
                        },
                        Err(error) => GenerationControlResponse::rejected(format!("{error:#}")),
                    };
                let _ = response.send(answer);
            }
            ChannelEvent::Msg(GenerationControlMessage::ApplicationRegistryPrepared(finished)) => {
                runtime.application_registry_prepared = Some(finished);
                runtime.maybe_finish_application_registry_preparation();
            }
            ChannelEvent::Msg(GenerationControlMessage::ConfirmBundledApplications(request)) => {
                let response = runtime.confirm_bundled_application_replacement(
                    &request.request_id,
                    &request.build_id,
                    &request.applications,
                    &request.activation_token,
                );
                let _ = request.response.send(response);
            }
            ChannelEvent::Msg(GenerationControlMessage::Confirm(request)) => {
                let response = runtime
                    .confirm_active_generation(&request.candidate_id, &request.activation_token);
                let _ = request.response.send(response);
            }
            ChannelEvent::Msg(GenerationControlMessage::Observe(request)) => {
                let _ = request.response.send(GenerationControlResponse::Observed {
                    version: GENERATION_CONTROL_VERSION,
                    observation: runtime.desktop_observation(),
                });
            }
            ChannelEvent::Msg(GenerationControlMessage::CapturePerformance(request)) => {
                let response = match runtime.begin_performance_capture(request.window) {
                    Ok(()) => GenerationControlResponse::PerformanceCapturing {
                        version: GENERATION_CONTROL_VERSION,
                        interval_seconds: request.window.interval.as_secs(),
                        window_seconds: request.window.duration.as_secs(),
                    },
                    Err(error) => GenerationControlResponse::rejected(format!("{error:#}")),
                };
                let _ = request.response.send(response);
            }
            ChannelEvent::Msg(GenerationControlMessage::Inventory(request)) => {
                runtime.start_ui_inventory(request);
            }
            ChannelEvent::Closed => warn!(
                event = "generation_control_channel_closed",
                "preview activation control is no longer available"
            ),
        })
        .map_err(|error| anyhow!("insert generation control channel: {error}"))?;

    Ok(sender)
}

#[cfg(test)]
#[derive(Clone)]
pub(super) struct HeadlessGenerationControl(channel::Sender<GenerationControlMessage>, Arc<File>);

/// Exercises the real control path in a sealed test session without spawning a listener thread.
/// Still enforces peer credentials, protocol version, session syntax, and physical-intent proof.
#[cfg(test)]
pub(super) fn headless_generation_control_dispatcher(
    event_loop: &mut EventLoop<'static, Runtime>,
    session: &ApplicationSession,
    catalog: &File,
) -> Result<HeadlessGenerationControl> {
    ensure!(
        session.harness.is_some(),
        "a headless control endpoint requires a harness session"
    );
    Ok(HeadlessGenerationControl(
        insert_generation_control_dispatcher(event_loop)?,
        Arc::new(catalog.try_clone()?),
    ))
}

#[cfg(test)]
pub(super) fn headless_generation_control_connection(
    stream: UnixStream,
    session_uid: u32,
    sender: &HeadlessGenerationControl,
) -> Result<()> {
    handle_generation_control_connection(stream, session_uid, &sender.0, Some(&sender.1))
}

fn generation_control_server(
    listener: UnixListener,
    session_uid: u32,
    sender: channel::Sender<GenerationControlMessage>,
    catalog: Arc<File>,
) {
    let active_connections = Arc::new(AtomicUsize::new(0));
    let mut refusals = AcceptRefusals::new();
    loop {
        match accept_on_listener_thread(&mut refusals, || listener.accept(), None) {
            Accepted::Connection {
                value: (stream, _), ..
            } => {
                let Some(permit) = acquire_generation_control_connection(&active_connections)
                else {
                    warn!(
                        event = "generation_control_connection_limit",
                        limit = MAX_GENERATION_CONTROL_CONNECTIONS,
                        "dropping excess generation-control connection"
                    );
                    drop(stream);
                    continue;
                };
                let connection_sender = sender.clone();
                let catalog = Arc::clone(&catalog);
                if let Err(error) = thread::Builder::new()
                    .name("seeddesk-generation-control-request".to_owned())
                    .spawn(move || {
                        let _permit = permit;
                        if let Err(error) = handle_generation_control_connection(
                            stream,
                            session_uid,
                            &connection_sender,
                            Some(&catalog),
                        ) {
                            warn!(event = "generation_control_request_rejected", %error);
                        }
                    })
                {
                    warn!(event = "generation_control_worker_start_failed", %error);
                }
            }
            Accepted::Paused { .. } => {}
            Accepted::Failed(error) => {
                error!(event = "generation_control_accept_failed", %error);
                seeddesk_wait::descriptor_limit::pause(None);
            }
        }
    }
}

fn handle_generation_control_connection(
    mut stream: UnixStream,
    session_uid: u32,
    sender: &channel::Sender<GenerationControlMessage>,
    catalog: Option<&File>,
) -> Result<()> {
    let peer_uid = unix_peer_uid(&stream).context("read generation control peer credentials")?;
    if peer_uid != session_uid {
        bail!("generation control peer UID {peer_uid} is not the desktop UID {session_uid}");
    }
    stream.set_read_timeout(Some(GENERATION_CONTROL_IO_TIMEOUT))?;
    stream.set_write_timeout(Some(GENERATION_CONTROL_IO_TIMEOUT))?;
    // Only an app call passing files attaches descriptors; they arrive with
    // the request's first bytes and close with it unless that call takes them.
    let (encoded, descriptors) = crate::unix_socket::read_to_end_with_descriptors(
        &stream,
        MAX_GENERATION_CONTROL_MESSAGE_BYTES + 1,
    )
    .context("read generation control request")?;
    let response = resolve_generation_control_request(
        &stream,
        &encoded,
        descriptors,
        session_uid,
        sender,
        catalog,
    )?;
    write_generation_control_response(&mut stream, &response)
}

fn dispatch_sync_request(
    sender: &channel::Sender<GenerationControlMessage>,
    unavailable_reason: &str,
    timeout_label: &str,
    build: impl FnOnce(mpsc::SyncSender<GenerationControlResponse>) -> GenerationControlMessage,
) -> GenerationControlResponse {
    let (response_sender, response_receiver) = mpsc::sync_channel(1);
    if sender.send(build(response_sender)).is_err() {
        return GenerationControlResponse::rejected(unavailable_reason);
    }
    response_receiver
        .recv_timeout(GENERATION_CONTROL_IO_TIMEOUT)
        .unwrap_or_else(|error| {
            GenerationControlResponse::rejected(format!("{timeout_label} timed out: {error}"))
        })
}

fn dispatch_controlled_request(
    sender: &channel::Sender<GenerationControlMessage>,
    operation: &str,
    build: impl FnOnce(ControlledReloadResponse) -> GenerationControlMessage,
) -> GenerationControlResponse {
    let (response_sender, response_receiver) = mpsc::sync_channel(1);
    let lifecycle = Arc::new(AtomicU8::new(CONTROL_RELOAD_PENDING));
    let response = ControlledReloadResponse {
        sender: response_sender,
        lifecycle: Arc::clone(&lifecycle),
    };
    if sender.send(build(response)).is_err() {
        lifecycle.store(CONTROL_RELOAD_CANCELLED, Ordering::Release);
        return GenerationControlResponse::rejected("generation control event loop is unavailable");
    }
    await_controlled_response(response_receiver, &lifecycle, operation)
}

fn resolve_generation_control_request(
    stream: &UnixStream,
    encoded: &[u8],
    descriptors: Vec<OwnedFd>,
    session_uid: u32,
    sender: &channel::Sender<GenerationControlMessage>,
    catalog: Option<&File>,
) -> Result<GenerationControlResponse> {
    if encoded.len() > MAX_GENERATION_CONTROL_MESSAGE_BYTES {
        return Ok(GenerationControlResponse::rejected(
            "generation control request exceeds the protocol limit",
        ));
    }
    let request: GenerationControlRequest = match serde_json::from_slice(encoded) {
        Ok(request) => request,
        Err(error) => {
            return Ok(GenerationControlResponse::rejected(format!(
                "invalid generation control request: {error}"
            )));
        }
    };
    if request.version != GENERATION_CONTROL_VERSION {
        return Ok(GenerationControlResponse::rejected(format!(
            "unsupported generation control version {}",
            request.version
        )));
    }
    let (session, passed_files): (&str, &[crate::window_access::AppCallFile]) =
        match &request.command {
            GenerationControlCommand::WindowSession {
                session,
                request:
                    crate::window_access::WindowSessionCommand::Operate {
                        request: crate::window_access::WindowOperation::AppCall { files, .. },
                    },
            } => (session, files),
            _ => ("", &[]),
        };
    if descriptors.len() != passed_files.len() {
        return Ok(GenerationControlResponse::rejected(
            "The request passed a different number of files than it names.",
        ));
    }
    // Check passed files on this connection thread, never the compositor loop (FUSE/network FS may
    // stall).
    let passed_files = match passed_files
        .iter()
        .cloned()
        .zip(descriptors)
        .map(|(named, file)| super::service_app_calls::PassedFile::admit(named, file))
        .collect::<Result<Vec<_>>>()
    {
        Ok(files) => files,
        Err(error) => {
            warn!(
                event = "app_call_files_refused",
                session = %session,
                error = %format!("{error:#}")
            );
            return Ok(GenerationControlResponse::rejected(format!(
                "The call was not sent: {error:#}."
            )));
        }
    };
    let response = match request.command {
        GenerationControlCommand::ProcessFacts { processes } => {
            // This connection already belongs to the session user, and this
            // request thread performs all procfs I/O away from rendering/input.
            let processes =
                crate::process_facts::collect(Path::new("/proc"), session_uid, &processes)?;
            GenerationControlResponse::ProcessFacts {
                version: GENERATION_CONTROL_VERSION,
                processes,
            }
        }
        GenerationControlCommand::ActivateBundle { candidate_id } => {
            if let Err(error) = validate_candidate_id(&candidate_id) {
                return Ok(GenerationControlResponse::rejected(format!("{error:#}")));
            }
            let catalog = catalog.context("generation source catalog is unavailable")?;
            // Admission owns the source while the request waits for the
            // snapshot worker. The worker takes its own lease before reading.
            let _source_lease =
                seeddesk_core::generation_bundle::lifetime::CatalogLease::acquire(catalog)?;
            dispatch_controlled_activation(sender, candidate_id)
        }
        GenerationControlCommand::ActivateApplications {
            preview_id,
            build_id,
            catalog,
            applications,
            removed,
        } => {
            let catalogs = BTreeMap::from([(build_id.clone(), catalog)]);
            dispatch_direct_application_activation(
                sender,
                preview_id,
                build_id,
                catalogs,
                applications,
                removed,
                BTreeMap::new(),
                None,
            )
            .unwrap_or_else(GenerationControlResponse::rejected)
        }
        GenerationControlCommand::ActivateApplicationBuilds {
            preview_id,
            build_id,
            catalogs,
            applications,
            removed,
        } => {
            if catalogs.is_empty() || catalogs.len() > MAX_REPOSITORY_APPLICATIONS {
                return Ok(GenerationControlResponse::rejected(
                    "direct application activation names no build or too many builds",
                ));
            }
            if let Err(error) = catalogs
                .keys()
                .try_for_each(|build| validate_build_identity(build))
            {
                return Ok(GenerationControlResponse::rejected(format!("{error:#}")));
            }
            dispatch_direct_application_activation(
                sender,
                preview_id,
                build_id,
                catalogs,
                applications,
                removed,
                BTreeMap::new(),
                None,
            )
            .unwrap_or_else(GenerationControlResponse::rejected)
        }
        GenerationControlCommand::ActivateScopedApplications {
            preview_id,
            build_id,
            catalogs,
            applications,
            removed,
            expected_user_applications,
            expected_active_generation,
        } => {
            if expected_user_applications.is_empty() {
                return Ok(GenerationControlResponse::rejected(
                    "scoped activation names no repository app identities",
                ));
            }
            dispatch_direct_application_activation(
                sender,
                preview_id,
                build_id,
                catalogs,
                applications,
                removed,
                expected_user_applications,
                expected_active_generation,
            )
            .unwrap_or_else(GenerationControlResponse::rejected)
        }
        GenerationControlCommand::ReplaceBundledApplications {
            request_id,
            build_id,
            applications,
        } => {
            if let Err(error) = validate_opaque_request_id("replacement request ID", &request_id)
                .and_then(|()| validate_build_identity(&build_id))
            {
                return Ok(GenerationControlResponse::rejected(format!("{error:#}")));
            }
            if applications.is_empty() {
                return Ok(GenerationControlResponse::rejected(
                    "bundled application replacement names no applications",
                ));
            }
            if applications.len() > MAX_APPLICATIONS {
                return Ok(GenerationControlResponse::rejected(
                    "bundled application replacement names too many applications",
                ));
            }
            if applications
                .keys()
                .any(|identifier| !valid_application_artifact_name(identifier))
            {
                return Ok(GenerationControlResponse::rejected(
                    "bundled application replacement has an invalid application ID",
                ));
            }
            if applications.values().any(|path| !path.is_absolute()) {
                return Ok(GenerationControlResponse::rejected(
                    "bundled application replacement paths must be absolute",
                ));
            }
            dispatch_controlled_request(sender, "bundled application replacement", |response| {
                GenerationControlMessage::ReplaceBundledApplications(
                    ControlledBundledApplicationReplacement {
                        request_id,
                        build_id,
                        applications,
                        response,
                    },
                )
            })
        }
        GenerationControlCommand::UpdateUserApplications {
            catalog,
            applications,
            build_inputs,
            removed,
        } => {
            if let Err(error) =
                validate_user_application_update(catalog.as_deref(), &applications, &removed)
            {
                return Ok(GenerationControlResponse::rejected(format!("{error:#}")));
            }
            if build_inputs.keys().any(|id| !applications.contains_key(id))
                || build_inputs.values().any(|key| !is_lower_hex_64(key))
            {
                return Ok(GenerationControlResponse::rejected(
                    "invalid user application build-input identity",
                ));
            }
            dispatch_controlled_request(sender, "user application change", |response| {
                GenerationControlMessage::UpdateUserApplications(ControlledUserApplicationUpdate {
                    catalog,
                    applications,
                    build_inputs,
                    removed,
                    response,
                })
            })
        }
        GenerationControlCommand::UserApplications {} => dispatch_sync_request(
            sender,
            "generation control event loop is unavailable",
            "reading the user applications",
            GenerationControlMessage::UserApplications,
        ),
        GenerationControlCommand::ConfirmUserApplications {
            seeddesk,
            current,
            failed,
        } => {
            if validate_build_identity(&seeddesk).is_err()
                || current.len() > MAX_REPOSITORY_APPLICATIONS
                || failed.len() > MAX_REPOSITORY_APPLICATIONS
                || current
                    .keys()
                    .chain(failed.iter())
                    .any(|id| !crate::repository_apps::valid_repository_app_id(id))
                || !current.values().all(|key| is_lower_hex_64(key))
            {
                return Ok(GenerationControlResponse::rejected(
                    "invalid confirmation of user application builds",
                ));
            }
            dispatch_sync_request(
                sender,
                "generation control event loop is unavailable",
                "confirming the user application builds",
                |response| GenerationControlMessage::ConfirmUserApplications {
                    seeddesk,
                    current,
                    failed,
                    response,
                },
            )
        }
        GenerationControlCommand::ConfirmBundledApplications {
            request_id,
            build_id,
            applications,
            activation_token,
        } => {
            if let Err(error) = validate_opaque_request_id("replacement request ID", &request_id)
                .and_then(|()| validate_build_identity(&build_id))
                .and_then(|()| validate_activation_token(&activation_token))
            {
                return Ok(GenerationControlResponse::rejected(format!("{error:#}")));
            }
            if applications.is_empty() || applications.len() > MAX_APPLICATIONS {
                return Ok(GenerationControlResponse::rejected(
                    "bundled application confirmation names no applications or too many",
                ));
            }
            if !sorted_unique_application_ids(&applications)
                || applications
                    .iter()
                    .any(|identifier| !valid_application_artifact_name(identifier))
            {
                return Ok(GenerationControlResponse::rejected(
                    "bundled application confirmation has an invalid, repeated, or unsorted application ID set",
                ));
            }
            dispatch_sync_request(
                sender,
                "generation control event loop is unavailable",
                "bundled application confirmation",
                |response| {
                    GenerationControlMessage::ConfirmBundledApplications(
                        ControlledBundledApplicationConfirmation {
                            request_id,
                            build_id,
                            applications,
                            activation_token,
                            response,
                        },
                    )
                },
            )
        }
        // The broker's own build identity is a compiled-in constant, so the
        // query is answered here without involving the compositor event loop.
        GenerationControlCommand::DesktopContract {} => {
            GenerationControlResponse::DesktopContract {
                version: GENERATION_CONTROL_VERSION,
                contract_key: seeddesk_desktop_contract::current(),
            }
        }
        GenerationControlCommand::BrokerIdentity {} => GenerationControlResponse::Identity {
            version: GENERATION_CONTROL_VERSION,
            build_id: crate::build_id().to_owned(),
        },
        GenerationControlCommand::BundleLifetime {} => {
            let metadata = catalog
                .context("generation source catalog is unavailable")?
                .metadata()?;
            GenerationControlResponse::BundleLifetime {
                version: GENERATION_CONTROL_VERSION,
                lifetime_version: seeddesk_core::generation_bundle::lifetime::VERSION,
                catalog_device: metadata.dev(),
                catalog_inode: metadata.ino(),
            }
        }
        GenerationControlCommand::ObserveDesktop {} => dispatch_sync_request(
            sender,
            "desktop observation event loop is unavailable",
            "desktop observation",
            |response| GenerationControlMessage::Observe(ControlledDesktopObservation { response }),
        ),
        GenerationControlCommand::CapturePerformance {
            interval_seconds,
            window_seconds,
        } => {
            let window =
                match crate::performance::CaptureWindow::declared(interval_seconds, window_seconds)
                {
                    Ok(window) => window,
                    Err(error) => {
                        return Ok(GenerationControlResponse::rejected(format!("{error:#}")));
                    }
                };
            dispatch_sync_request(
                sender,
                "generation control event loop is unavailable",
                "performance capture request",
                |response| {
                    GenerationControlMessage::CapturePerformance(ControlledPerformanceCapture {
                        window,
                        response,
                    })
                },
            )
        }
        GenerationControlCommand::UiInventory {} => {
            let (response_sender, response_receiver) = mpsc::sync_channel(1);
            // Held on the request thread's stack so any exit path (answer, disconnect, or error)
            // drops it and immediately frees the broker's single collection slot.
            let reader = Arc::new(());
            if sender
                .send(GenerationControlMessage::Inventory(ControlledUiInventory {
                    response: response_sender,
                    reader: Arc::downgrade(&reader),
                }))
                .is_err()
            {
                GenerationControlResponse::rejected(
                    "semantic UI inventory event loop is unavailable",
                )
            } else {
                let Some(response) = await_ui_inventory_response(stream, &response_receiver) else {
                    bail!("the reader waiting for a semantic UI inventory closed its connection");
                };
                response
            }
        }
        GenerationControlCommand::WindowSession { session, request } => {
            if !crate::window_access::valid_session(&session) {
                return Ok(GenerationControlResponse::rejected(
                    "The window session is invalid.",
                ));
            }
            let (response, receiver) = mpsc::sync_channel(1);
            if sender
                .send(GenerationControlMessage::WindowSession {
                    session,
                    request,
                    files: passed_files,
                    response,
                })
                .is_err()
            {
                GenerationControlResponse::rejected("Window control is unavailable.")
            } else {
                await_window_session_response(&receiver)
            }
        }
        GenerationControlCommand::ConfirmActive {
            candidate_id,
            activation_token,
        } => {
            if let Err(error) = validate_candidate_id(&candidate_id)
                .and_then(|()| validate_activation_token(&activation_token))
            {
                return Ok(GenerationControlResponse::rejected(format!("{error:#}")));
            }
            dispatch_sync_request(
                sender,
                "generation control event loop is unavailable",
                "active-generation confirmation",
                |response| {
                    GenerationControlMessage::Confirm(ControlledGenerationConfirmation {
                        candidate_id,
                        activation_token,
                        response,
                    })
                },
            )
        }
    };
    Ok(response)
}

const WINDOW_SESSION_ANSWER: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.window_session_answer");
const WINDOW_SESSION_ANSWER_POLL: Duration = Duration::from_millis(100);

/// The kernel only ends a wait early; the watchdog decides whether the
/// broker failed to answer. A sealed session can therefore stop its clock
/// while the real request thread hands work to the real broker loop.
fn await_window_session_response(
    responses: &mpsc::Receiver<GenerationControlResponse>,
) -> GenerationControlResponse {
    let deadline = WINDOW_SESSION_ANSWER.deadline(GENERATION_CONTROL_IO_TIMEOUT);
    loop {
        match responses.recv_timeout(WINDOW_SESSION_ANSWER_POLL) {
            Ok(GenerationControlResponse::WindowSessionPicture {
                version,
                reply,
                picture,
            }) => {
                return GenerationControlResponse::WindowSession {
                    version,
                    reply: picture.attach(*reply),
                }
            }
            Ok(response) => return response,
            Err(mpsc::RecvTimeoutError::Timeout) if !WINDOW_SESSION_ANSWER.expired(deadline) => {}
            Err(_) => {
                return GenerationControlResponse::rejected(
                    "Window control did not respond in time.",
                );
            }
        }
    }
}

/// Merges per-build preview catalogs into one catalog under `preview_build` and records each app's
/// own build ID. Each catalog must match its keyed build, and an app may appear in only one build.
fn read_direct_preview_catalogs(
    catalogs: &BTreeMap<String, PathBuf>,
    preview_build: &str,
    deadline: &OperationDeadline,
) -> Result<(RepositoryCatalog, BTreeMap<String, String>)> {
    let mut schema = None;
    let mut applications = Vec::new();
    let mut build_ids = BTreeMap::new();
    for (build, path) in catalogs {
        let catalog = read_repository_catalog_document(path)?;
        deadline.check("read direct application catalog")?;
        if catalog.build_id != *build {
            bail!(
                "direct app catalog build {:?} does not match requested build {build:?}",
                catalog.build_id
            );
        }
        if *schema.get_or_insert(catalog.schema) != catalog.schema {
            bail!("the direct app catalogs of one preview have different schemas");
        }
        for application in catalog.applications {
            if let Some(other) = build_ids.insert(application.id.clone(), build.clone()) {
                bail!(
                    "repository app {:?} is described by both build {other:?} and build {build:?}",
                    application.id
                );
            }
            applications.push(application);
        }
    }
    let catalog = RepositoryCatalog {
        schema: schema.context("a direct app preview names at least one catalog")?,
        build_id: preview_build.to_owned(),
        applications,
    };
    validate_repository_catalog(&catalog).context("validate the direct app catalogs together")?;
    Ok((catalog, build_ids))
}

/// Validate one direct app preview and hand it to the loop: the answer the
/// loop gave, or why the request is refused before it gets there.
#[allow(clippy::too_many_arguments)]
fn dispatch_direct_application_activation(
    sender: &channel::Sender<GenerationControlMessage>,
    preview_id: String,
    build_id: String,
    catalogs: BTreeMap<String, PathBuf>,
    applications: BTreeMap<String, PathBuf>,
    removed: BTreeSet<String>,
    expected_user_applications: BTreeMap<String, ExpectedUserApplication>,
    expected_active_generation: Option<ExpectedActiveGeneration>,
) -> std::result::Result<GenerationControlResponse, String> {
    validate_candidate_id(&preview_id)
        .and_then(|()| validate_build_identity(&build_id))
        .map_err(|error| format!("{error:#}"))?;
    if applications.len() > MAX_REPOSITORY_APPLICATIONS
        || removed.len() > MAX_REPOSITORY_APPLICATIONS
    {
        return Err(
            "direct application activation supplies too many repository changes".to_owned(),
        );
    }
    if applications
        .keys()
        .any(|identifier| !valid_repository_app_id(identifier))
        || removed.iter().any(|identifier| {
            !valid_repository_app_id(identifier) || applications.contains_key(identifier)
        })
    {
        return Err(
            "direct application activation has an invalid or contradictory repository app ID set"
                .to_owned(),
        );
    }
    if catalogs.values().any(|path| !path.is_absolute())
        || applications.values().any(|path| !path.is_absolute())
    {
        return Err("direct application activation paths must be absolute".to_owned());
    }
    if catalogs.is_empty()
        || catalogs.len() > MAX_REPOSITORY_APPLICATIONS
        || expected_user_applications.len() > MAX_REPOSITORY_APPLICATIONS
    {
        return Err(
            "direct activation supplies invalid or too many build catalogs or scoped identities"
                .to_owned(),
        );
    }
    catalogs
        .keys()
        .try_for_each(|build| validate_build_identity(build))
        .map_err(|error| format!("{error:#}"))?;
    for (identifier, expected) in &expected_user_applications {
        if !valid_repository_app_id(identifier)
            || !(applications.contains_key(identifier) || removed.contains(identifier))
        {
            return Err(
                "scoped identity is outside the changed or removed applications".to_owned(),
            );
        }
        expected.validate().map_err(|error| format!("{error:#}"))?;
    }
    if let Some(expected) = &expected_active_generation {
        expected.validate().map_err(|error| format!("{error:#}"))?;
    }
    Ok(dispatch_controlled_request(
        sender,
        "direct application activation",
        |response| {
            GenerationControlMessage::ActivateApplications(ControlledApplicationActivation {
                preview_id,
                build_id,
                catalogs,
                applications,
                removed,
                expected_user_applications,
                expected_active_generation,
                response,
            })
        },
    ))
}

fn dispatch_controlled_activation(
    sender: &channel::Sender<GenerationControlMessage>,
    candidate_id: String,
) -> GenerationControlResponse {
    dispatch_controlled_request(sender, "generation activation", |response| {
        GenerationControlMessage::Activate(ControlledGenerationReload {
            candidate_id,
            response: response.sender,
            lifecycle: response.lifecycle,
        })
    })
}

fn await_controlled_response(
    response_receiver: mpsc::Receiver<GenerationControlResponse>,
    lifecycle: &AtomicU8,
    operation: &str,
) -> GenerationControlResponse {
    match response_receiver.recv_timeout(GENERATION_CONTROL_IO_TIMEOUT) {
        Ok(response) => response,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            if cancel_pending_control_reload(lifecycle) {
                GenerationControlResponse::rejected(format!(
                    "{operation} timed out before it started and was cancelled"
                ))
            } else if lifecycle.load(Ordering::Acquire) == CONTROL_RELOAD_CANCELLED {
                GenerationControlResponse::rejected(format!(
                    "{operation} was cancelled before it started"
                ))
            } else {
                response_receiver.recv().unwrap_or_else(|error| {
                    GenerationControlResponse::rejected(format!(
                        "{operation} result was lost: {error}"
                    ))
                })
            }
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            GenerationControlResponse::rejected(format!("{operation} result channel disconnected"))
        }
    }
}

pub(super) fn cancel_pending_control_reload(lifecycle: &AtomicU8) -> bool {
    lifecycle
        .compare_exchange(
            CONTROL_RELOAD_PENDING,
            CONTROL_RELOAD_CANCELLED,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_ok()
}

pub(super) fn start_pending_control_reload(lifecycle: &AtomicU8) -> bool {
    lifecycle
        .compare_exchange(
            CONTROL_RELOAD_PENDING,
            CONTROL_RELOAD_STARTED,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_ok()
}

pub(super) fn finish_controlled_reload(
    response: ControlledReloadResponse,
    result: GenerationControlResponse,
) {
    let should_send = response
        .lifecycle
        .try_update(Ordering::AcqRel, Ordering::Acquire, |state| {
            (state != CONTROL_RELOAD_CANCELLED).then_some(CONTROL_RELOAD_FINISHED)
        })
        .is_ok();
    if should_send {
        let _ = response.sender.send(result);
    }
}

/// Pre-loop shape check: non-empty change, valid unique app IDs, `catalog` present iff installing,
/// and absolute paths. Preparation later checks whether `removed` IDs exist and installed binaries
/// match the catalog.
fn validate_user_application_update(
    catalog: Option<&Path>,
    applications: &BTreeMap<String, PathBuf>,
    removed: &BTreeSet<String>,
) -> Result<()> {
    ensure!(
        !applications.is_empty() || !removed.is_empty(),
        "the user application change installs and removes nothing"
    );
    ensure!(
        applications.len() <= MAX_REPOSITORY_APPLICATIONS
            && removed.len() <= MAX_REPOSITORY_APPLICATIONS,
        "the user application change names more than {MAX_REPOSITORY_APPLICATIONS} applications"
    );
    ensure!(
        applications
            .keys()
            .chain(removed)
            .all(|identifier| valid_repository_app_id(identifier)),
        "the user application change names an invalid application ID"
    );
    ensure!(
        removed
            .iter()
            .all(|identifier| !applications.contains_key(identifier)),
        "the user application change both installs and removes one application"
    );
    ensure!(
        catalog.is_some() != applications.is_empty(),
        "a user application change carries a catalog exactly when it installs applications"
    );
    ensure!(
        catalog.is_none_or(Path::is_absolute)
            && applications.values().all(|path| path.is_absolute()),
        "user application change paths must be absolute"
    );
    Ok(())
}

fn validate_activation_token(token: &str) -> Result<()> {
    let parsed = Uuid::parse_str(token).context("activation token is not an opaque UUID")?;
    if parsed.to_string() != token {
        bail!("activation token is not in canonical lowercase UUID form");
    }
    Ok(())
}

fn write_generation_control_response(
    stream: &mut UnixStream,
    response: &GenerationControlResponse,
) -> Result<()> {
    let encoded = serde_json::to_vec(response).context("encode generation control response")?;
    let limit = if matches!(response, GenerationControlResponse::WindowSession { .. }) {
        crate::window_access::MAX_RESPONSE_BYTES
    } else {
        MAX_GENERATION_CONTROL_MESSAGE_BYTES
    };
    if encoded.len() > limit {
        bail!("generation control response exceeds the protocol limit");
    }
    stream
        .write_all(&encoded)
        .context("write generation control response")?;
    Ok(())
}

pub(super) fn unix_peer_credentials(stream: &UnixStream) -> io::Result<libc::ucred> {
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length = libc::socklen_t::try_from(std::mem::size_of::<libc::ucred>())
        .expect("ucred size fits socklen_t");
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut credentials).cast(),
            &raw mut length,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    if length as usize != std::mem::size_of::<libc::ucred>() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "kernel returned an incomplete Unix peer credential",
        ));
    }
    Ok(credentials)
}

pub(super) fn unix_peer_uid(stream: &UnixStream) -> io::Result<u32> {
    Ok(unix_peer_credentials(stream)?.uid)
}

pub(super) fn unix_peer_pid(stream: &UnixStream) -> io::Result<u32> {
    let pid = unix_peer_credentials(stream)?.pid;
    if pid <= 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "kernel returned a non-positive Unix peer process id",
        ));
    }
    u32::try_from(pid).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "kernel returned an out-of-range Unix peer process id",
        )
    })
}

fn ui_inventory_source(
    application_id: String,
    window: Option<u64>,
    reply: WidgetInventoryProviderReply,
) -> UiInventorySource {
    match reply {
        WidgetInventoryProviderReply::Provided { inventory } => UiInventorySource {
            authentication: inventory.authentication,
            application_id,
            window,
            status: if inventory.nodes_complete {
                UiInventorySourceStatus::Complete
            } else {
                UiInventorySourceStatus::Truncated
            },
            build_id: Some(inventory.build_id),
            nodes_total: inventory.nodes_total,
            nodes_complete: inventory.nodes_complete,
            nodes: inventory.nodes,
        },
        WidgetInventoryProviderReply::Unsupported => UiInventorySource {
            authentication: None,
            application_id,
            window,
            status: UiInventorySourceStatus::Unsupported,
            build_id: None,
            nodes_total: None,
            nodes_complete: false,
            nodes: Vec::new(),
        },
        WidgetInventoryProviderReply::Unavailable => UiInventorySource {
            authentication: None,
            application_id,
            window,
            status: UiInventorySourceStatus::Unavailable,
            build_id: None,
            nodes_total: None,
            nodes_complete: false,
            nodes: Vec::new(),
        },
    }
}

/// Max hold time (20s) for the single UI inventory slot when a generation never answers. Long
/// enough for slow starved desktops above the generation's own bound, yet short enough to reply
/// before the client's socket timeout.
pub(super) const MAX_UI_INVENTORY_COLLECTION: Duration = Duration::from_secs(20);
const UI_INVENTORY_READER_POLL: Duration = Duration::from_millis(200);
pub(super) const UI_INVENTORY_COLLECTION: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.ui_inventory_collection");
const UI_INVENTORY_ANSWER: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.ui_inventory_answer");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UiInventoryRetirement {
    ReaderGone,
    Expired,
    GenerationUnavailable,
    /// The worker this collection was sent to has been replaced since; the
    /// one standing now was never asked and cannot answer it.
    WorkerReplaced,
}

impl UiInventoryRetirement {
    /// Returns accurate per-cause failure reasons so a caller is never misled into chasing a
    /// concurrent caller when the previous reader actually vanished or the generation hung.
    pub(super) fn reason(self) -> String {
        match self {
            // Nothing reads this: the reader it would go to is what has gone.
            // It exists so that every release has one answer and one wording.
            Self::ReaderGone => {
                "the reader waiting for this semantic UI inventory closed its connection".to_owned()
            }
            Self::Expired => format!(
                "the active desktop generation did not answer this semantic UI inventory within \
                 {} seconds",
                MAX_UI_INVENTORY_COLLECTION.as_secs()
            ),
            Self::GenerationUnavailable => "the active desktop generation could not collect \
                 semantic UI inventory: it stopped answering while this collection was \
                 outstanding"
                .to_owned(),
            Self::WorkerReplaced => "the active desktop generation could not collect \
                 semantic UI inventory: the worker it was sent to was replaced while this \
                 collection was outstanding"
                .to_owned(),
        }
    }

    /// The content-free token a structured log files the release under.
    fn cause(self) -> &'static str {
        match self {
            Self::ReaderGone => "reader_gone",
            Self::Expired => "expired",
            Self::GenerationUnavailable => "generation_unavailable",
            Self::WorkerReplaced => "worker_replaced",
        }
    }
}

/// Opening phrase is matched for retry by the VM harness; update both in the same commit.
pub(super) fn ui_inventory_busy_reason() -> String {
    format!(
        "another semantic UI inventory is already being collected for a reader that is still \
         waiting; that collection ends within {} seconds",
        MAX_UI_INVENTORY_COLLECTION.as_secs()
    )
}

/// Matched for retry by tests/vm/vm_acceptance/interactive.py; update both in the same commit.
pub(super) const UI_INVENTORY_SOURCES_CHANGED: &str =
    "the visible semantic UI source set changed while it was being collected";

pub(super) const RUNNING_WORKER_THREADS_MAX_BYTES: usize = 4096;

/// Captures per-thread `/proc/<pid>` state, wchan, kernel stack, and read-syscall fd targets once
/// right before stopping a failed running worker. Truncates at a UTF-8 boundary within
/// `RUNNING_WORKER_THREADS_MAX_BYTES` before appending overflow count and `fd0`/`fd1`.
fn running_worker_threads(pid: u32) -> String {
    running_worker_threads_in(Path::new(&format!("/proc/{pid}")))
}

pub(super) fn running_worker_threads_in(proc_pid: &Path) -> String {
    const MAX_THREADS: usize = 16;
    const MAX_STACK_FRAMES: usize = 12;
    let read = |path: PathBuf| std::fs::read_to_string(path).unwrap_or_default();
    let mut threads: Vec<u32> = std::fs::read_dir(proc_pid.join("task"))
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
                .collect()
        })
        .unwrap_or_default();
    threads.sort_unstable();
    let mut description = String::new();
    for tid in threads.iter().take(MAX_THREADS) {
        let task_dir = proc_pid.join("task").join(tid.to_string());
        let state = read(task_dir.join("stat"))
            .rsplit(") ")
            .next()
            .and_then(|fields| fields.split(' ').next())
            .unwrap_or("?")
            .to_owned();
        let wchan = read(task_dir.join("wchan"));
        let stack = read(task_dir.join("stack"))
            .lines()
            .take(MAX_STACK_FRAMES)
            .filter_map(|line| line.split_whitespace().nth(1))
            .collect::<Vec<_>>()
            .join("<");
        // Resolves arg 0 of a blocked read syscall via `/proc` to tell apart waiting on the broker
        // request pipe, an idle pipe, or an open file.
        let blocked_on = blocked_descriptor(proc_pid, &task_dir, &read).unwrap_or_default();
        description.push_str(&format!(
            "{tid}:{state}:{}:{stack}{blocked_on}; ",
            wchan.trim()
        ));
        if description.len() >= RUNNING_WORKER_THREADS_MAX_BYTES {
            description.truncate(description.floor_char_boundary(RUNNING_WORKER_THREADS_MAX_BYTES));
            break;
        }
    }
    if threads.len() > MAX_THREADS {
        description.push_str(&format!("+{} more", threads.len() - MAX_THREADS));
    }
    // The worker's protocol pipes, so a blocked read on descriptor 0 or on
    // some other pipe can be told apart in the same line.
    for descriptor in [0, 1] {
        if let Ok(target) = std::fs::read_link(proc_pid.join("fd").join(descriptor.to_string())) {
            description.push_str(&format!(" fd{descriptor}={}", target.to_string_lossy()));
        }
    }
    description
}

/// Parses `/proc/<pid>/task/<tid>/syscall` to resolve arg 0 for `read(2)`, `readv(2)`,
/// `pread64(2)`, and `recvfrom(2)` via `readlink` on `/proc/<pid>/fd/<n>`.
fn blocked_descriptor(
    proc_pid: &Path,
    task_dir: &Path,
    read: &dyn Fn(PathBuf) -> String,
) -> Option<String> {
    let line = read(task_dir.join("syscall"));
    let mut fields = line.split_whitespace();
    let number: u32 = fields.next()?.parse().ok()?;
    let name = match number {
        0 => "read",
        17 => "pread64",
        19 => "readv",
        45 => "recvfrom",
        _ => return None,
    };
    let descriptor = fields.next()?;
    let descriptor = u32::from_str_radix(descriptor.trim_start_matches("0x"), 16).ok()?;
    let target = std::fs::read_link(proc_pid.join("fd").join(descriptor.to_string()))
        .map(|target| target.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "?".to_owned());
    Some(format!(":{name}(fd {descriptor} -> {target})"))
}

/// Retires the single pending UI inventory on completion, reader exit, unavailable generation,
/// worker replacement, or timeout. `WorkerReplaced` is separate because display-revert recovery
/// clears the generation error while spawning a fresh worker that was never asked, which otherwise
/// stalled display-confirmation reads until timeout.
pub(super) fn retire_finished_ui_inventory(
    pending: &mut Option<PendingControlledUiInventory>,
    now: Instant,
    generation_can_collect: bool,
    current_worker: Option<u32>,
) -> Option<UiInventoryRetirement> {
    let retirement = {
        let collecting = pending.as_ref()?;
        // Reader first: a collection with nobody waiting for it is over
        // whatever else is true of it, and the answer below reaches no one.
        if collecting.reader.strong_count() == 0 {
            UiInventoryRetirement::ReaderGone
        } else if !generation_can_collect {
            UiInventoryRetirement::GenerationUnavailable
        } else if collecting.worker != current_worker {
            UiInventoryRetirement::WorkerReplaced
        } else if now >= collecting.deadline {
            UiInventoryRetirement::Expired
        } else {
            return None;
        }
    };
    let collecting = pending.take().expect("the pending collection just read");
    let _ = collecting
        .response
        .send(GenerationControlResponse::rejected(retirement.reason()));
    Some(retirement)
}

/// Polls the client `UnixStream` while awaiting the broker's reply; returns `None` if the reader
/// disconnects so the broker's single collection slot is released at once.
fn await_ui_inventory_response(
    stream: &UnixStream,
    responses: &mpsc::Receiver<GenerationControlResponse>,
) -> Option<GenerationControlResponse> {
    let deadline = UI_INVENTORY_ANSWER.deadline(GENERATION_CONTROL_IO_TIMEOUT);
    loop {
        let remaining = UI_INVENTORY_ANSWER.remaining(deadline);
        if remaining.is_zero() {
            return Some(GenerationControlResponse::rejected(
                "semantic UI inventory timed out",
            ));
        }
        match responses.recv_timeout(remaining.min(UI_INVENTORY_READER_POLL)) {
            Ok(response) => return Some(response),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Some(GenerationControlResponse::rejected(
                    "semantic UI inventory event loop is unavailable",
                ));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if connection_hung_up(stream) {
                    return None;
                }
            }
        }
    }
}

/// Clients half-close write after sending, so EOF is normal; only POLLHUP/POLLERR signals
/// disconnect.
pub(super) fn connection_hung_up(stream: &UnixStream) -> bool {
    let mut watched = libc::pollfd {
        fd: stream.as_raw_fd(),
        // events: 0 still reports POLLHUP, POLLERR, and POLLNVAL in revents.
        events: 0,
        revents: 0,
    };
    // SAFETY: one initialized descriptor this borrow keeps open, and a zero
    // timeout, so `poll` reads the pointer and returns without blocking.
    let ready = unsafe { libc::poll(&mut watched, 1, 0) };
    ready > 0 && watched.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
}

pub(super) fn truncate_ui_inventory_nodes(sources: &mut [UiInventorySource], limit: usize) {
    let mut remaining = limit;
    for source in sources {
        if source.nodes.len() > remaining {
            source.nodes.truncate(remaining);
            source.nodes_complete = false;
            source.status = UiInventorySourceStatus::Truncated;
        }
        remaining = remaining.saturating_sub(source.nodes.len());
    }
}

pub(super) fn measure_ui_inventory(inventory: UiInventory) -> Result<(UiInventory, usize)> {
    let response = GenerationControlResponse::Inventory {
        version: GENERATION_CONTROL_VERSION,
        inventory,
    };
    let size = serde_json::to_vec(&response)?.len();
    let GenerationControlResponse::Inventory { inventory, .. } = response else {
        unreachable!()
    };
    Ok((inventory, size))
}
pub(super) fn inventory_completeness(inventory: &mut UiInventory) {
    inventory.complete = inventory.sources_complete
        && inventory
            .sources
            .iter()
            .all(|source| source.status == UiInventorySourceStatus::Complete);
}
pub(super) fn fit_ui_inventory(
    mut inventory: UiInventory,
    budget: usize,
    mut probe: impl FnMut(),
) -> Result<UiInventory> {
    truncate_ui_inventory_nodes(&mut inventory.sources, MAX_UI_INVENTORY_NODES);
    inventory.ui_revision = "0".repeat(64);
    inventory_completeness(&mut inventory);
    let (mut inventory, size) = measure_ui_inventory(inventory)?;
    if size > budget {
        let original = inventory;
        let count = original
            .sources
            .iter()
            .map(|source| source.nodes.len())
            .sum::<usize>();
        let mut low = 0;
        let mut high = count;
        // Prefix serialized size is monotone: dropping a node saves more than the truncated-status
        // delta.
        while low < high {
            let middle = low + (high - low).div_ceil(2);
            let mut candidate = original.clone();
            truncate_ui_inventory_nodes(&mut candidate.sources, middle);
            inventory_completeness(&mut candidate);
            probe();
            let (_, size) = measure_ui_inventory(candidate)?;
            if size <= budget {
                low = middle;
            } else {
                high = middle - 1;
            }
        }
        inventory = original;
        truncate_ui_inventory_nodes(&mut inventory.sources, low);
        inventory_completeness(&mut inventory);
    }
    inventory.ui_revision = ui_inventory_revision(
        &inventory.desktop_build_id,
        inventory.sources_total,
        inventory.sources_complete,
        &inventory.sources,
    )?;
    validate_ui_inventory(&inventory)?;
    let (inventory, size) = measure_ui_inventory(inventory)?;
    ensure!(
        size <= budget,
        "semantic UI inventory source metadata exceeds the protocol limit"
    );
    Ok(inventory)
}

/// Catalog-only in-place refresh must never reuse a worker after a desktop failure or ambiguous
/// protocol exchange; those require starting a fresh worker.
pub(super) fn desktop_worker_can_refresh_repository_catalog(
    desktop_failed: bool,
    exchange_usable: bool,
) -> bool {
    !desktop_failed && exchange_usable
}

pub(super) const DESKTOP_ADMISSION_NOTICE: &str = "The desktop could not finish this change";

impl Runtime {
    fn visible_ui_inventory_windows(&self) -> (usize, Vec<(u64, String)>) {
        let visible = self
            .wayland
            .windows
            .iter()
            .filter(|window| window.mapped && window.presentation.shown);
        let sources_total = visible.clone().count().saturating_add(1);
        let windows = visible
            .take(MAX_UI_INVENTORY_SOURCES.saturating_sub(1))
            .map(|window| {
                let application_id = self
                    .observed_window_connection(window)
                    .map(|(_instance, application_id)| application_id)
                    .unwrap_or_else(|| "unmanaged-window".to_owned());
                (window.id, application_id)
            })
            .collect();
        (sources_total, windows)
    }

    fn generation_can_collect_ui_inventory(&self) -> bool {
        self.desktop_restored && self.wayland.desktop_error.is_none()
    }

    /// Called every event-loop turn to retire any finished, disconnected, or expired UI inventory
    /// so nothing holds the single collection slot past its bound.
    pub(super) fn maintain_ui_inventory(&mut self) {
        let collecting = self.generation_can_collect_ui_inventory();
        let Some(retirement) = retire_finished_ui_inventory(
            &mut self.pending_ui_inventory,
            UI_INVENTORY_COLLECTION.now(),
            collecting,
            self.wayland.desktop.worker_identity(),
        ) else {
            return;
        };
        warn!(
            event = "ui_inventory_collection_retired",
            cause = retirement.cause(),
            "the semantic UI inventory collection slot is free again; the next read starts a new \
             collection"
        );
    }

    /// Starts one semantic UI inventory collection for the headless session
    /// harness, exactly as a trusted reader on the control socket does. The
    /// returned reference is the reader: dropping it gives the slot up.
    #[cfg(test)]
    pub(super) fn request_ui_inventory(
        &mut self,
    ) -> (mpsc::Receiver<GenerationControlResponse>, Arc<()>) {
        let (response, received) = mpsc::sync_channel(1);
        let reader = Arc::new(());
        self.start_ui_inventory(ControlledUiInventory {
            response,
            reader: Arc::downgrade(&reader),
        });
        (received, reader)
    }

    fn start_ui_inventory(&mut self, controlled: ControlledUiInventory) {
        let reject = |response: mpsc::SyncSender<GenerationControlResponse>, reason: &str| {
            let _ = response.send(GenerationControlResponse::rejected(reason));
        };
        // Retire any finished collection before admitting a new reader; otherwise a stale
        // unanswered read permanently rejects all subsequent inventory reads for the session.
        self.maintain_ui_inventory();
        if !self.generation_can_collect_ui_inventory() {
            reject(
                controlled.response,
                "the active desktop generation is not available for semantic UI inventory",
            );
            return;
        }
        if self.pending_ui_inventory.is_some() {
            reject(controlled.response, &ui_inventory_busy_reason());
            return;
        }

        let (sources_total, visible) = self.visible_ui_inventory_windows();
        let request = self.next_ui_inventory_request;
        self.next_ui_inventory_request = request.wrapping_add(1).max(1);
        self.pending_ui_inventory = Some(PendingControlledUiInventory {
            request,
            sources_total,
            sources_complete: sources_total <= MAX_UI_INVENTORY_SOURCES,
            windows: visible,
            response: controlled.response,
            reader: controlled.reader,
            deadline: UI_INVENTORY_COLLECTION.deadline(MAX_UI_INVENTORY_COLLECTION),
            worker: self.wayland.desktop.worker_identity(),
        });
        self.dispatch_desktop_event(DesktopEvent::UiInventoryRequested { request });
        // Dispatch may fail the generation synchronously; retire immediately so the reader does not
        // wait out the timeout.
        self.maintain_ui_inventory();
    }

    pub(super) fn complete_ui_inventory(
        &mut self,
        request: u64,
        desktop: WidgetInventoryPayload,
        sources_total: usize,
        sources_complete: bool,
        windows: Vec<WidgetInventoryWindowReply>,
    ) {
        let Some(pending) = self.pending_ui_inventory.take() else {
            return;
        };
        if pending.request != request {
            self.pending_ui_inventory = Some(pending);
            return;
        }
        let response_sender = pending.response;
        let result = (|| -> Result<UiInventory> {
            let (current_sources_total, current_windows) = self.visible_ui_inventory_windows();
            ensure!(
                current_sources_total == pending.sources_total
                    && current_windows == pending.windows,
                "{UI_INVENTORY_SOURCES_CHANGED}"
            );
            ensure!(
                sources_total == pending.sources_total
                    && sources_complete == pending.sources_complete,
                "desktop generation changed semantic UI inventory source completeness"
            );
            ensure!(
                windows.len() == pending.windows.len()
                    && windows
                        .iter()
                        .zip(&pending.windows)
                        .all(|(reply, expected)| reply.window == expected.0),
                "desktop generation changed the semantic UI inventory window set"
            );
            validate_widget_inventory_payload(&desktop)
                .context("validate desktop semantic UI inventory")?;
            ensure!(
                desktop.build_id == self.wayland.desktop.manifest.build_id,
                "desktop semantic UI inventory names a different generation build"
            );

            let mut sources = Vec::with_capacity(windows.len().saturating_add(1));
            sources.push(ui_inventory_source(
                "seeddesk-desktop".to_owned(),
                None,
                WidgetInventoryProviderReply::Provided { inventory: desktop },
            ));
            for (reply, (window, application_id)) in windows.into_iter().zip(pending.windows) {
                sources.push(ui_inventory_source(
                    application_id,
                    Some(window),
                    reply.reply,
                ));
            }

            truncate_ui_inventory_nodes(&mut sources, MAX_UI_INVENTORY_NODES);
            let inventory = UiInventory {
                schema: UI_INVENTORY_SCHEMA,
                sequence: self.wayland.state_revision,
                session_id: self.run_id.clone(),
                broker_build_id: crate::build_id().to_owned(),
                desktop_build_id: self.wayland.desktop.manifest.build_id.clone(),
                ui_revision: String::new(),
                sources_total: pending.sources_total,
                sources_complete: pending.sources_complete,
                complete: false,
                sources,
            };
            fit_ui_inventory(inventory, MAX_GENERATION_CONTROL_MESSAGE_BYTES, || {})
        })();
        let response = match result {
            Ok(inventory) => GenerationControlResponse::Inventory {
                version: GENERATION_CONTROL_VERSION,
                inventory,
            },
            Err(error) => GenerationControlResponse::rejected(format!(
                "semantic UI inventory was rejected: {error:#}"
            )),
        };
        let _ = response_sender.send(response);
    }

    pub(super) fn synchronize_active_desktop(&mut self) -> Result<()> {
        let migrated = self.restore_active_desktop_state()?;
        info!(
            event = "desktop_generation_activated",
            initial = true,
            pid = self.wayland.desktop.pid(),
            build_id = %self.wayland.desktop.manifest.build_id,
            windows = migrated.windows.len()
        );
        Ok(())
    }

    /// Validates a generation response and fills back an unchanged scene from `before`
    /// afterward—post-validation so shorthand honesty is checked, and pre-downstream so consumers
    /// never see a missing scene.
    pub(super) fn validated_migration(
        before: &DesktopState,
        mut state: DesktopState,
    ) -> Result<DesktopState> {
        // Expands composition splices before validation so validation sees a uniform composition
        // shape and rejects splices targeting the wrong base.
        state.resolve_composition_splices_from(before)?;
        // Resolves named raster images to broker-held allocations before validation so they can be
        // checked and their validated pixels and GPU textures reused instead of recreated.
        state.resolve_held_raster_images_from(before)?;
        validate_migration(before, &state)?;
        state.adopt_unchanged_scene_from(before);
        Ok(state)
    }

    /// Prepare GPU programs outside composition, before a candidate changes any live state.
    pub(super) fn prepare_gpu_migration(
        &mut self,
        before: &DesktopState,
        state: DesktopState,
    ) -> Result<DesktopState> {
        let state = self.validated_migration_for_current_display(before, state)?;
        self.prepare_source_resource_transaction(|runtime| {
            runtime.prepare_gpu_migration_inner(state)
        })
    }

    /// Malformed policy still fails validation. A valid proposal whose native
    /// resources cannot be admitted is only a failed operation, with the old
    /// resources and desktop left accepted.
    pub(super) fn prepare_desktop_answer(
        &mut self,
        before: &DesktopState,
        state: DesktopState,
    ) -> Result<Option<DesktopState>> {
        let state = self.validated_migration_for_current_display(before, state)?;
        // Reject stale theme_access if withdrawn in flight, unless ScenePlane::Exclusive (lock).
        if state.theme_access.is_some()
            && state.theme_access.as_ref() != self.active_desktop_theme_access()
            && state.appearance.scene_plane != ScenePlane::Exclusive
        {
            return Ok(None);
        }
        match self.prepare_source_resource_transaction(|runtime| {
            runtime.prepare_gpu_migration_inner(state)
        }) {
            Ok(state) => Ok(Some(state)),
            Err(error) => {
                error!(event = "desktop_resource_admission_refused", error = %format_args!("{error:#}"));
                self.desktop_admission_notice();
                Ok(None)
            }
        }
    }

    pub(super) fn desktop_answer_can_apply(&self, state: &DesktopState) -> bool {
        !self.wayland.desktop_power.lock_required
            || (state.appearance.scene_plane == ScenePlane::Exclusive
                && state.focused_window.is_none())
    }

    pub(super) fn desktop_admission_notice(&mut self) {
        self.desktop_work.admission_notice_pending = true;
        if self.desktop_work.admission_notice_queued {
            return;
        }
        self.desktop_work.admission_notice_queued = true;
        self.dispatch_desktop_event(DesktopEvent::OperationalNotice {
            summary: DESKTOP_ADMISSION_NOTICE.to_owned(),
            body: "SeedDesk could not prepare this change. Your desktop is still available. Close an unused window or finish another operation, then try again. If this keeps happening, ask Mutator to inspect the failure.".to_owned(),
        });
    }

    fn validated_migration_for_current_display(
        &self,
        before: &DesktopState,
        state: DesktopState,
    ) -> Result<DesktopState> {
        let mut state = Self::validated_migration(before, state)?;
        if self.display_trial.is_some() || self.display_save.is_some() {
            ensure!(
                state.appearance.output_colors == before.appearance.output_colors,
                "a pending display transaction freezes its selected color pipeline"
            );
            // A save can restore the prior pipeline while this exact request
            // is still being answered. Validate against what was asked, then
            // retain the transaction owner's newer live pipeline.
            state.appearance.output_colors = self.wayland.desktop_appearance.output_colors.clone();
        }
        Ok(state)
    }

    fn prepare_gpu_migration_inner(&mut self, state: DesktopState) -> Result<DesktopState> {
        let _span = performance::span(Phase::GpuProgramPrepare);
        if state.appearance.output_colors != self.wayland.desktop_appearance.output_colors {
            self.prepare_output_colors(&state.appearance.output_colors, None)?;
        }
        let active = Some(&self.wayland.desktop_appearance.gpu_scene);
        for device in self.devices.values_mut() {
            device.raster_textures.gpu.prepare(
                &mut device.renderer,
                &state.appearance.gpu_scene,
                active,
            )?;
            let source_grids: Vec<_> = device.surfaces.values().map(SurfaceRuntime::grid).collect();
            device.raster_textures.prepare_generation_sources(
                &mut device.renderer,
                &state,
                &source_grids,
            )?;
            if device.raster_textures.source_management_ready() {
                for grid in &source_grids {
                    let count = source_grids
                        .iter()
                        .filter(|g| {
                            g.device_width == grid.device_width
                                && g.device_height == grid.device_height
                        })
                        .count();
                    device.raster_textures.managed.prepare_workload_counted(
                        &mut device.renderer,
                        *grid,
                        &state.appearance.gpu_scene,
                        count,
                    )?;
                }
                let grids: Vec<_> = device
                    .surfaces
                    .values()
                    .map(|s| effect_grid(s, s.grid(), self.model.pointer()).0)
                    .collect();
                for grid in grids {
                    device.raster_textures.managed.prepare_workload(
                        &mut device.renderer,
                        grid,
                        &state.appearance.gpu_scene,
                    )?;
                }
            }
        }
        #[cfg(test)]
        if let Some(rendering) = self.software_rendering.as_mut() {
            rendering.raster_textures.gpu.prepare(
                &mut rendering.renderer,
                &state.appearance.gpu_scene,
                active,
            )?;
            let source_grids: Vec<_> = self
                .virtual_outputs
                .values()
                .map(SurfaceRuntime::grid)
                .collect();
            rendering.raster_textures.prepare_generation_sources(
                &mut rendering.renderer,
                &state,
                &source_grids,
            )?;
            if rendering.raster_textures.source_management_ready() {
                for grid in &source_grids {
                    let count = source_grids
                        .iter()
                        .filter(|g| {
                            g.device_width == grid.device_width
                                && g.device_height == grid.device_height
                        })
                        .count();
                    rendering.raster_textures.managed.prepare_workload_counted(
                        &mut rendering.renderer,
                        *grid,
                        &state.appearance.gpu_scene,
                        count,
                    )?;
                }
                let grids: Vec<_> = self
                    .virtual_outputs
                    .values()
                    .map(|s| effect_grid(s, s.grid(), self.model.pointer()).0)
                    .collect();
                for grid in grids {
                    rendering.raster_textures.managed.prepare_workload(
                        &mut rendering.renderer,
                        grid,
                        &state.appearance.gpu_scene,
                    )?;
                }
            }
        }
        Ok(state)
    }

    /// Validates held-frame changes before a Restore alters input policy or commits registries.
    /// Restore may only keep/show/hide/release existing broker pixels: no input-event boundary
    /// defines a new capture instant, and allocating mid-transaction would add a fallible commit
    /// step.
    pub(super) fn validate_restored_held_desktop(
        &self,
        before: &DesktopState,
        restored: &DesktopState,
    ) -> Result<()> {
        let before_frame = before.appearance.held_desktop_frame;
        if self.wayland.desktop_appearance.held_desktop_frame != before_frame {
            bail!("the desktop snapshot disagrees with the active held-frame declaration");
        }
        match (before_frame, self.held_desktop.as_ref()) {
            (None, None) => {}
            (Some(declared), Some(held)) if declared.frame == held.frame => {}
            (None, Some(_)) => bail!("broker-owned pixels outlived their held-frame declaration"),
            (Some(_), None) => {
                bail!("the active held-frame declaration has no broker-owned pixels")
            }
            (Some(_), Some(_)) => {
                bail!("the active held-frame declaration names different broker-owned pixels")
            }
        }
        if before_frame.is_none() && restored.appearance.held_desktop_frame.is_some() {
            bail!("desktop state restoration tried to take a new held desktop frame");
        }
        Ok(())
    }

    /// If a validated Restore released old pixels during preparation, a failed publication must
    /// restore them from `retired_held_desktop` before clearing the slot; discarded GPU caches
    /// rebuild from those immutable rasters.
    pub(super) fn rollback_restored_held_desktop_transition(&mut self) {
        if self.held_desktop.is_none() {
            self.held_desktop = self.retired_held_desktop.take();
        }
    }

    /// Reconciles canonical changes via the normal event path instead of Restore because Restore
    /// cancels auth and drops process-local input, which mapping a background window must not do.
    /// Runs drag re-arm and client window moves once its answer is adopted.
    pub(super) fn reconcile_active_desktop_state(&mut self) -> Result<()> {
        if let Some(error) = self.wayland.desktop_error.as_deref() {
            bail!("reconcile canonical state into active desktop generation: {error}");
        }
        self.queue_desktop_work(DesktopWork::Reconcile);
        if let Some(error) = self.wayland.desktop_error.as_deref() {
            bail!("reconcile canonical state into active desktop generation: {error}");
        }
        Ok(())
    }

    /// Builds the Restore snapshot from canonical state plus exported generation-private state; a
    /// dead worker drops that state (falling back to canonical + saved prefs and forcing
    /// `keep_session_locked`), while a healthy refusal must abort before restoring or activating.
    pub(super) fn desktop_snapshot_for_restore(&mut self) -> Result<DesktopState> {
        self.finish_outstanding_desktop_work();
        let generation_state = match self.exported_generation_state()? {
            Some(generation_state) => generation_state,
            None => {
                self.keep_session_locked();
                serde_json::Value::Null
            }
        };
        let mut state = self.wayland.desktop_snapshot_for_generation();
        state.generation_state = generation_state;
        Ok(state)
    }

    /// Test accessor for the standing generation's exported private state (or none if lost); a
    /// healthy refusal preserves that state and aborts handover rather than discarding it.
    #[cfg(test)]
    pub(in crate::compositor) fn standing_generation_state(&mut self) -> Result<serde_json::Value> {
        Ok(self
            .exported_generation_state()?
            .unwrap_or(serde_json::Value::Null))
    }

    /// The standing generation's private state, with `None` when the worker
    /// has lost it. A healthy refusal preserves that state and stops the
    /// handover instead of silently discarding it.
    fn exported_generation_state(&mut self) -> Result<Option<serde_json::Value>> {
        // The export is one exchange like any other, so it waits for the
        // answer already on its way rather than overtaking it.
        self.finish_outstanding_desktop_work();
        if self.wayland.desktop_error.is_some()
            || !self.wayland.desktop.exchange_usable()
            || !self.wayland.desktop.holds_desktop()
        {
            return Ok(None);
        }
        match self.wayland.desktop.export() {
            Ok(ExportState::Ready(state)) => Ok(Some(state)),
            Ok(ExportState::Refused(reason)) => {
                bail!("desktop generation refused to export its state: {reason}")
            }
            // A local request failure that left the exchange intact has not
            // lost the generation's state either. Only a retired transport
            // permits recovery without that state.
            Err(error) if self.wayland.desktop.exchange_usable() => Err(error),
            Err(error) => {
                warn!(
                    event = "desktop_generation_state_lost",
                    %error,
                    "the standing desktop generation could not hand over its own state, so \
                     what is restored next starts from the canonical desktop and saved \
                     preferences alone"
                );
                Ok(None)
            }
        }
    }

    fn restore_active_desktop_state(&mut self) -> Result<DesktopState> {
        self.cancel_session_authentication();
        self.update_desktop_environment();
        let before = self.desktop_snapshot_for_restore()?;
        let migrated = self
            .wayland
            .desktop
            .restore(&before, &self.repository_catalog)
            .context("restore canonical state into active desktop generation")?;
        let migrated = self.prepare_gpu_migration(&before, migrated)?;
        self.validate_restored_held_desktop(&before, &migrated)?;
        self.apply_keyboard_if_changed(&self.wayland.desktop.keyboard_after_restore().clone())?;
        self.prepare_held_desktop_transition(migrated.appearance.held_desktop_frame)
            .context("apply held desktop frame during active-state reconciliation")?;
        let export_epoch = self.wayland.desktop.runtime_export_epoch();
        if let Err(error) = self.wayland.desktop.commit_runtime_exports(export_epoch) {
            self.rollback_restored_held_desktop_transition();
            return Err(error);
        }
        self.wayland.set_local_text_input(None);
        self.apply_desktop_state(&migrated);
        self.wayland
            .set_local_text_input(self.wayland.desktop.text_input_after_restore());
        self.desktop_store.generation_restored();
        self.finish_held_desktop_response();
        self.desktop_restored = true;
        self.wayland.rearm_active_toplevel_drag();
        self.forward_pending_window_move();
        Ok(migrated)
    }

    /// Validate canonical restore before replacing a failed worker while keeping apps and Wayland
    /// resources live. Does not trust or export the failed worker's state, and keeps any lock
    /// screen via `Runtime::keep_session_locked` first.
    pub(super) fn restart_failed_desktop_worker(&mut self) -> Result<()> {
        self.finish_outstanding_desktop_work();
        self.maintain_desktop_service_requests();
        self.close_active_desktop_service_requests();
        self.update_desktop_environment();
        self.keep_session_locked();
        let before = self.wayland.desktop_snapshot_for_generation();
        let deadline =
            OperationDeadline::after(MAX_RELOAD_TRANSACTION_DURATION, "desktop recovery");
        let mut replacement = DesktopWorker::start_with_deadline(
            &self.wayland.desktop.path,
            &self.application_session,
            self.broker_mount_namespace.as_raw_fd(),
            self.login_session
                .as_ref()
                .map(LoginSession::generation_cgroup_procs),
            Some(&deadline),
        )?;
        ensure!(
            replacement.manifest == self.wayland.desktop.manifest,
            "the retained desktop worker changed its declared capabilities"
        );
        replacement.expect_runtime_export_epoch(self.wayland.desktop.runtime_export_epoch());
        let restored = replacement.restore_with_deadline(
            &before,
            &self.repository_catalog,
            Some(&deadline),
        )?;
        let restored = self.prepare_gpu_migration(&before, restored)?;
        self.validate_restored_held_desktop(&before, &restored)?;
        self.apply_keyboard_if_changed(replacement.keyboard_after_restore())?;
        self.prepare_held_desktop_transition(restored.appearance.held_desktop_frame)?;
        if let Err(error) =
            replacement.commit_runtime_exports(self.wayland.desktop.runtime_export_epoch())
        {
            self.rollback_restored_held_desktop_transition();
            self.apply_keyboard_if_changed(&self.wayland.desktop.keyboard_after_restore().clone())?;
            return Err(error);
        }
        self.apply_desktop_state(&restored);
        self.desktop_store.generation_restored();
        self.finish_held_desktop_response();
        let mut previous = std::mem::replace(&mut self.wayland.desktop, replacement);
        // Records whether the worker already exited (e.g. signal-killed workers leave no log of
        // their own), distinguishing crashes from hangs.
        match previous.try_wait() {
            Ok(Some(status)) => warn!(
                event = "desktop_worker_had_exited",
                pid = previous.pid(),
                %status
            ),
            // Captures scheduler states, wait channels, kernel stacks, and `readlink` targets of
            // blocked read fds/`fd0`/`fd1` before killing a hung worker, as it leaves no other
            // trace.
            Ok(None) => warn!(
                event = "desktop_worker_still_running",
                pid = previous.pid(),
                threads = %running_worker_threads(previous.pid())
            ),
            Err(error) => warn!(
                event = "desktop_worker_status_unknown",
                pid = previous.pid(),
                %error
            ),
        }
        previous.stop();
        self.wayland.desktop_error = None;
        self.wayland.desktop_failure_shape = None;
        self.desktop_generation_recovered_externally();
        self.restore_desktop_service_subscriptions();
        info!(
            event = "desktop_worker_recovered",
            pid = self.wayland.desktop.pid()
        );
        Ok(())
    }

    pub(super) fn update_desktop_environment(&mut self) {
        if crate::clock::behaviour_since(self.last_application_session_control_scan)
            >= APPLICATION_SESSION_CONTROL_SAFETY_SCAN
        {
            self.refresh_all_application_session_control();
            self.last_application_session_control_scan = crate::clock::behaviour();
        }
        self.wayland
            .pointer_positions
            .observe_for_generation(self.model.pointer());
        self.wayland.desktop_outputs = self.model.outputs().to_vec();
        self.wayland.desktop_displays = self.display_inventory();
        self.wayland.desktop_disabled_displays = self.disabled_display_inventory();
        self.update_display_trial_status();
        self.wayland.desktop_output_globals = self
            .sorted_surface_keys()
            .into_iter()
            .filter_map(|key| self.surface(key))
            .map(|surface| surface.output.clone())
            .collect();
        self.wayland.synchronize_surface_scales();
    }

    fn reload_desktop_generation(
        &mut self,
        target: GenerationTarget,
        prepared: PreparedCandidate,
    ) -> GenerationControlResponse {
        let _span = performance::span(Phase::GenerationReload);
        let failed_target = target.clone();
        self.with_registry_image_transaction(move |runtime| {
            let result = begin_generation_reload_transaction(&runtime.application_session)
                .and_then(|deadline| {
                    runtime.try_reload_desktop_generation(&target, prepared, &deadline)
                });
            runtime.generation_reload_response(&target, result)
        })
        .unwrap_or_else(|error| self.generation_reload_response(&failed_target, Err(error)))
    }

    fn check_scoped_preview(
        &self,
        scoped: &BTreeMap<String, ExpectedUserApplication>,
        expected_active: Option<&ExpectedActiveGeneration>,
    ) -> Result<()> {
        if let Some(expected) = expected_active {
            expected.check(&self.active_generation)?;
        }
        for (identifier, expected) in scoped {
            ensure!(
                !self
                    .wayland
                    .desktop
                    .manifest
                    .applications
                    .iter()
                    .any(|app| &app.id == identifier),
                "scoped preview {identifier:?} is owned by the desktop generation"
            );
            ensure!(
                expected.matches(self.user_applications.entries.get(identifier)),
                "the installed identity of {identifier:?} changed before its repository preview could commit"
            );
        }
        Ok(())
    }

    fn start_application_registry_preview(
        &mut self,
        request: ControlledApplicationActivation,
        sender: channel::Sender<GenerationControlMessage>,
    ) {
        let ControlledApplicationActivation {
            preview_id,
            build_id: expected_build_id,
            catalogs: catalog_paths,
            applications: replacements,
            removed,
            expected_user_applications,
            expected_active_generation,
            response,
        } = request;
        if response.lifecycle.load(Ordering::Acquire) == CONTROL_RELOAD_CANCELLED {
            return;
        }
        if self.reload_pending.is_some()
            || self.reload_preparing.is_some()
            || self.application_registry_preparing.is_some()
        {
            finish_controlled_reload(
                response,
                GenerationControlResponse::rejected(
                    "a desktop or application-registry change is already armed or being prepared; try the app preview after it finishes",
                ),
            );
            return;
        }

        if let Err(error) = self.check_scoped_preview(
            &expected_user_applications,
            expected_active_generation.as_ref(),
        ) {
            finish_controlled_reload(
                response,
                GenerationControlResponse::rejected(format!("{error:#}")),
            );
            return;
        }

        let id = Uuid::new_v4();
        let worker_id = id;
        let active_directory = self.application_host.active_directory.clone();
        let session = self.application_session.clone();
        let worker_build_id = expected_build_id.clone();
        let application_count = replacements.len();
        let worker = thread::Builder::new()
            .name("seeddesk-application-snapshot".to_owned())
            .spawn(move || {
                let result = (|| {
                    let _span = performance::span(Phase::GenerationSnapshot);
                    let deadline = OperationDeadline::after(
                        MAX_GENERATION_SNAPSHOT_DURATION,
                        "application registry preparation",
                    );
                    let (catalog, build_ids) =
                        read_direct_preview_catalogs(&catalog_paths, &worker_build_id, &deadline)?;
                    let sources = snapshot_application_builds(
                        &active_directory,
                        &replacements,
                        ExpectedBuilds::PerApplication(&build_ids),
                        &session,
                        &deadline,
                    )?;
                    deadline.check("finish direct application preparation")?;
                    Ok(PreparedApplicationRegistryInputs::DirectPreview {
                        catalog,
                        sources,
                        build_ids,
                    })
                })();
                if sender
                    .send(GenerationControlMessage::ApplicationRegistryPrepared(
                        ApplicationRegistryPreparationFinished {
                            id: worker_id,
                            result,
                        },
                    ))
                    .is_err()
                {
                    warn!(
                        event = "application_snapshot_result_lost",
                        "the compositor loop ended before app-preview preparation finished"
                    );
                }
            });
        match worker {
            Ok(_) => {
                info!(
                    event = "application_snapshot_started",
                    id = %id,
                    preview_id,
                    applications = application_count,
                    "copying and verifying direct app-preview executables without blocking the compositor loop"
                );
                self.application_registry_preparing = Some(PreparingApplicationRegistryChange {
                    id,
                    request: PendingApplicationRegistryChange::DirectPreview {
                        preview_id,
                        build_id: expected_build_id,
                        removed,
                        expected_user_applications,
                        expected_active_generation,
                        response: Some(response),
                    },
                    superseded: false,
                });
            }
            Err(error) => finish_controlled_reload(
                response,
                GenerationControlResponse::rejected(format!(
                    "start direct application preparation worker: {error}"
                )),
            ),
        }
    }

    fn start_bundled_application_replacement(
        &mut self,
        request_id: String,
        expected_build_id: String,
        replacements: BTreeMap<String, PathBuf>,
        response: ControlledReloadResponse,
        sender: channel::Sender<GenerationControlMessage>,
    ) {
        if response.lifecycle.load(Ordering::Acquire) == CONTROL_RELOAD_CANCELLED {
            return;
        }
        if self.reload_pending.is_some()
            || self.reload_preparing.is_some()
            || self.application_registry_preparing.is_some()
        {
            finish_controlled_reload(
                response,
                GenerationControlResponse::rejected(
                    "a desktop or application-registry change is already armed or being prepared; replace bundled executables after it finishes",
                ),
            );
            return;
        }

        let id = Uuid::new_v4();
        let worker_id = id;
        let active_directory = self.application_host.active_directory.clone();
        let session = self.application_session.clone();
        let worker_build_id = expected_build_id.clone();
        let application_count = replacements.len();
        let worker = thread::Builder::new()
            .name("seeddesk-application-snapshot".to_owned())
            .spawn(move || {
                let result = (|| {
                    let _span = performance::span(Phase::GenerationSnapshot);
                    let deadline = OperationDeadline::after(
                        MAX_GENERATION_SNAPSHOT_DURATION,
                        "application registry preparation",
                    );
                    let sources = snapshot_bundled_applications(
                        &active_directory,
                        &replacements,
                        &worker_build_id,
                        &session,
                        &deadline,
                    )?;
                    deadline.check("finish bundled executable preparation")?;
                    Ok(PreparedApplicationRegistryInputs::ExecutableReplacement { sources })
                })();
                if sender
                    .send(GenerationControlMessage::ApplicationRegistryPrepared(
                        ApplicationRegistryPreparationFinished {
                            id: worker_id,
                            result,
                        },
                    ))
                    .is_err()
                {
                    warn!(
                        event = "application_snapshot_result_lost",
                        "the compositor loop ended before bundled-executable preparation finished"
                    );
                }
            });
        match worker {
            Ok(_) => {
                info!(
                    event = "application_snapshot_started",
                    id = %id,
                    request_id,
                    applications = application_count,
                    "copying and verifying bundled replacement executables without blocking the compositor loop"
                );
                self.application_registry_preparing = Some(PreparingApplicationRegistryChange {
                    id,
                    request: PendingApplicationRegistryChange::ExecutableReplacement {
                        request_id,
                        build_id: expected_build_id,
                        response: Some(response),
                    },
                    superseded: false,
                });
            }
            Err(error) => finish_controlled_reload(
                response,
                GenerationControlResponse::rejected(format!(
                    "start bundled executable preparation worker: {error}"
                )),
            ),
        }
    }

    /// Confirms asset-repo builds against this SeedDesk build
    /// (`UserApplicationLayer::confirm_current_builds`), starting held background halves on the
    /// next turn. Notifies once per app and SeedDesk build when a rebuild failed and its half stays
    /// held.
    fn confirm_user_application_builds(
        &mut self,
        seeddesk: &str,
        current: &BTreeMap<String, String>,
        failed: &BTreeSet<String>,
    ) -> Result<()> {
        let confirmed = self
            .user_applications
            .confirm_current_builds(seeddesk, current, failed)?;
        for id in &confirmed.started {
            info!(
                event = "background_half_released",
                application_id = %id,
                seeddesk,
                "the guardian found its installed build made for this SeedDesk build"
            );
        }
        for (id, title) in confirmed.tell {
            warn!(
                event = "background_half_rebuild_failed",
                application_id = %id,
                seeddesk,
                "its build is for an earlier SeedDesk and its rebuild failed, so its background half stays held"
            );
            self.dispatch_desktop_event(user_application_rebuild_failed_notice(&title));
        }
        Ok(())
    }

    /// Prepares a user-application layer change off-loop, probing executables and writing the full
    /// layer beside the kept store for `Self::apply_prepared_user_applications` to commit.
    fn start_user_application_update(
        &mut self,
        request: ControlledUserApplicationUpdate,
        sender: channel::Sender<GenerationControlMessage>,
    ) {
        let ControlledUserApplicationUpdate {
            catalog: catalog_path,
            applications: replacements,
            build_inputs,
            removed,
            response,
        } = request;
        if response.lifecycle.load(Ordering::Acquire) == CONTROL_RELOAD_CANCELLED {
            return;
        }
        if self.reload_pending.is_some()
            || self.reload_preparing.is_some()
            || self.application_registry_preparing.is_some()
        {
            finish_controlled_reload(
                response,
                GenerationControlResponse::rejected(
                    "a desktop or application-registry change is already armed or being prepared; change the user applications after it finishes",
                ),
            );
            return;
        }
        let store = match self.user_applications.store() {
            Ok(store) => store.to_path_buf(),
            Err(error) => {
                finish_controlled_reload(response, self.user_application_response(Err(error)));
                return;
            }
        };
        // The list as it is now, rather than as the last change to its folder
        // left it, so a repository listed a moment ago may install at once.
        self.adopt_repository_listing();
        let listing = self.user_applications.listing.clone();

        let id = Uuid::new_v4();
        let worker_id = id;
        let active_directory = self.application_host.active_directory.clone();
        let session = self.application_session.clone();
        let current = self.user_applications.entries.clone();
        let kept = self.user_applications.executables().map(str::to_owned);
        let installed = replacements.keys().cloned().collect::<BTreeSet<_>>();
        let worker = thread::Builder::new()
            .name("seeddesk-user-applications".to_owned())
            .spawn(move || {
                let result = (|| {
                    let _span = performance::span(Phase::GenerationSnapshot);
                    let deadline = OperationDeadline::after(
                        MAX_GENERATION_SNAPSHOT_DURATION,
                        "user application preparation",
                    );
                    let mut entries = current;
                    for identifier in &removed {
                        ensure!(
                            entries.remove(identifier).is_some(),
                            "user application {identifier:?} is not installed"
                        );
                    }
                    let sources = match catalog_path {
                        Some(catalog_path) => {
                            let catalog = read_repository_catalog_document(&catalog_path)?;
                            ensure!(
                                catalog.build_id != crate::build_identity::UNIDENTIFIED_BUILD_ID,
                                "the user application catalog names an unidentified build"
                            );
                            let catalogued = catalog
                                .applications
                                .iter()
                                .map(|application| application.id.as_str())
                                .collect::<BTreeSet<_>>();
                            let named = replacements
                                .keys()
                                .map(String::as_str)
                                .collect::<BTreeSet<_>>();
                            ensure!(
                                catalogued == named,
                                "the user application catalog holds {catalogued:?}, but executables are named for {named:?}"
                            );
                            deadline.check("read the user application catalog")?;
                            let sources = snapshot_bundled_applications(
                                &active_directory,
                                &replacements,
                                &catalog.build_id,
                                &session,
                                &deadline,
                            )?;
                            for application in catalog.applications {
                                ensure!(
                                    !application
                                        .repository
                                        .as_deref()
                                        .is_some_and(|repository| listing.unlists(repository)),
                                    "user application {:?} comes from the asset repository {:?}, which is no longer listed",
                                    application.id,
                                    application.repository.as_deref().unwrap_or_default()
                                );
                                entries.insert(
                                    application.id.clone(),
                                    UserApplicationEntry {
                                        build_id: catalog.build_id.clone(),
                                        build_inputs: build_inputs.get(&application.id).cloned(),
                                        application,
                                    },
                                );
                            }
                            Some(sources)
                        }
                        None => None,
                    };
                    validate_user_application_entries(&entries)?;
                    let version = prepare_user_application_version(
                        &store,
                        kept.as_deref(),
                        &entries,
                        &sources
                            .as_ref()
                            .map(|sources| sources.applications.clone())
                            .unwrap_or_default(),
                        &deadline,
                    )?;
                    deadline.check("finish user application preparation")?;
                    Ok(PreparedApplicationRegistryInputs::UserApplications {
                        entries,
                        sources,
                        version,
                    })
                })();
                if sender
                    .send(GenerationControlMessage::ApplicationRegistryPrepared(
                        ApplicationRegistryPreparationFinished {
                            id: worker_id,
                            result,
                        },
                    ))
                    .is_err()
                {
                    warn!(
                        event = "application_snapshot_result_lost",
                        "the compositor loop ended before the user application change was prepared"
                    );
                }
            });
        match worker {
            Ok(_) => {
                info!(
                    event = "user_application_change_started",
                    id = %id,
                    installed = installed.len(),
                    "copying, verifying and keeping user application executables without blocking the compositor loop"
                );
                self.application_registry_preparing = Some(PreparingApplicationRegistryChange {
                    id,
                    request: PendingApplicationRegistryChange::UserApplications {
                        installed,
                        response: Some(response),
                    },
                    superseded: false,
                });
            }
            Err(error) => finish_controlled_reload(
                response,
                self.user_application_response(Err(anyhow!(
                    "start the user application preparation worker: {error}"
                ))),
            ),
        }
    }

    /// Commits a prepared application change once no standing-generation answer is in flight,
    /// because an application preview restores the new catalog and must not overtake a pending
    /// answer.
    pub(super) fn maybe_finish_application_registry_preparation(&mut self) {
        #[cfg(test)]
        if self.application_registry_commit_held {
            return;
        }
        if self.application_registry_prepared.is_none()
            || !self.registry_images_ready_for_change()
            || !self.desktop_ready_for_handover()
        {
            return;
        }
        if let Some(finished) = self.application_registry_prepared.take() {
            self.finish_application_registry_preparation(finished);
        }
    }

    pub(super) fn finish_application_registry_preparation(
        &mut self,
        finished: ApplicationRegistryPreparationFinished,
    ) {
        if !self.registry_images_ready_for_change() {
            self.application_registry_prepared = Some(finished);
            return;
        }
        let id = finished.id;
        if let Err(error) = self.with_registry_image_transaction(move |runtime| {
            runtime.finish_application_registry_preparation_inner(finished);
        }) {
            self.finish_application_registry_preparation_inner(
                ApplicationRegistryPreparationFinished {
                    id,
                    result: Err(error),
                },
            );
        }
    }

    fn finish_application_registry_preparation_inner(
        &mut self,
        finished: ApplicationRegistryPreparationFinished,
    ) {
        let Some(preparing) = self.application_registry_preparing.take() else {
            warn!(
                event = "unexpected_application_snapshot_result",
                id = %finished.id,
                "discarding an app-registry preparation result with no matching request"
            );
            return;
        };
        if preparing.id != finished.id {
            warn!(
                event = "unexpected_application_snapshot_result",
                id = %finished.id,
                expected_id = %preparing.id,
                "discarding an unmatched app-registry preparation result"
            );
            self.application_registry_preparing = Some(preparing);
            return;
        }
        if preparing.superseded {
            drop(finished.result);
            info!(
                event = "application_snapshot_superseded",
                id = %finished.id,
                "discarded app-registry preparation superseded before commit"
            );
            return;
        }

        let generation_change_waiting =
            self.reload_pending.is_some() || self.reload_preparing.is_some();
        match preparing.request {
            PendingApplicationRegistryChange::DirectPreview {
                preview_id,
                build_id,
                removed,
                expected_user_applications,
                expected_active_generation,
                response,
            } => {
                let Some(response) = response else {
                    return;
                };
                if !start_pending_control_reload(&response.lifecycle) {
                    return;
                }
                let target = GenerationTarget::Candidate(preview_id.clone());
                let result = if generation_change_waiting {
                    self.generation_reload_response(
                        &target,
                        Err(anyhow!(
                            "a desktop generation reload superseded the prepared app preview"
                        )),
                    )
                } else {
                    match finished.result {
                        Ok(PreparedApplicationRegistryInputs::DirectPreview {
                            catalog,
                            sources,
                            build_ids,
                        }) => self.activate_prepared_application_registry_preview(
                            &preview_id,
                            &build_id,
                            catalog,
                            &sources,
                            &build_ids,
                            &removed,
                            &expected_user_applications,
                            expected_active_generation.as_ref(),
                        ),
                        Ok(_) => self.generation_reload_response(
                            &target,
                            Err(anyhow!(
                                "application preparation returned the wrong result kind"
                            )),
                        ),
                        Err(error) => self.generation_reload_response(
                            &target,
                            Err(error).context("prepare direct application preview off-loop"),
                        ),
                    }
                };
                finish_controlled_reload(response, result);
            }
            PendingApplicationRegistryChange::ExecutableReplacement {
                request_id,
                build_id,
                response,
            } => {
                let Some(response) = response else {
                    return;
                };
                if !start_pending_control_reload(&response.lifecycle) {
                    return;
                }
                let result = if generation_change_waiting {
                    self.bundled_application_replacement_response(
                        &request_id,
                        &build_id,
                        Err(anyhow!(
                            "a desktop generation reload superseded the prepared bundled executable replacement"
                        )),
                    )
                } else {
                    match finished.result {
                        Ok(PreparedApplicationRegistryInputs::ExecutableReplacement {
                            sources,
                        }) => self.replace_prepared_bundled_application_executables(
                            &request_id,
                            &build_id,
                            &sources,
                        ),
                        Ok(_) => self.bundled_application_replacement_response(
                            &request_id,
                            &build_id,
                            Err(anyhow!(
                                "application preparation returned the wrong result kind"
                            )),
                        ),
                        Err(error) => self.bundled_application_replacement_response(
                            &request_id,
                            &build_id,
                            Err(error).context("prepare bundled application replacement off-loop"),
                        ),
                    }
                };
                finish_controlled_reload(response, result);
            }
            PendingApplicationRegistryChange::UserApplications {
                installed,
                response,
            } => {
                let Some(response) = response else {
                    return;
                };
                if !start_pending_control_reload(&response.lifecycle) {
                    return;
                }
                let result = if generation_change_waiting {
                    self.user_application_response(Err(anyhow!(
                        "a desktop generation reload superseded the prepared user application change"
                    )))
                } else {
                    match finished.result {
                        Ok(PreparedApplicationRegistryInputs::UserApplications {
                            entries,
                            sources,
                            version,
                        }) => self.apply_prepared_user_applications(
                            entries,
                            sources.as_ref(),
                            version,
                            &installed,
                        ),
                        Ok(_) => self.user_application_response(Err(anyhow!(
                            "application preparation returned the wrong result kind"
                        ))),
                        Err(error) => self.user_application_response(
                            Err(error).context("prepare the user application change off-loop"),
                        ),
                    }
                };
                finish_controlled_reload(response, result);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn activate_prepared_application_registry_preview(
        &mut self,
        preview_id: &str,
        expected_build_id: &str,
        worktree_catalog: RepositoryCatalog,
        replacements: &BundledApplicationSnapshot,
        replacement_build_ids: &BTreeMap<String, String>,
        removed: &BTreeSet<String>,
        scoped: &BTreeMap<String, ExpectedUserApplication>,
        expected_active: Option<&ExpectedActiveGeneration>,
    ) -> GenerationControlResponse {
        let target = GenerationTarget::Candidate(preview_id.to_owned());
        let result = (|| {
            self.check_scoped_preview(scoped, expected_active)?;
            let mut suppression = self.repository_preview_suppression.clone();
            for identifier in replacements.applications.keys().chain(removed) {
                suppression.remove(identifier);
            }
            suppression.extend(scoped.clone());
            ensure!(
                suppression.len() <= MAX_REPOSITORY_APPLICATIONS,
                "too many scoped repository preview identities"
            );
            let deadline = begin_generation_reload_transaction(&self.application_session)?;
            if worktree_catalog.build_id != expected_build_id {
                bail!(
                    "direct app catalog build {:?} does not match requested build {:?}",
                    worktree_catalog.build_id,
                    expected_build_id
                );
            }
            // An empty delta claims the ordinary preview lifecycle without
            // replacing the registry, worker or any running client. Data
            // overlays can use its token and canonical-reload cancellation.
            if replacements.applications.is_empty() && removed.is_empty() {
                ensure!(
                    worktree_catalog.applications.is_empty(),
                    "an empty preview marker must carry an empty catalog"
                );
                deadline.check("commit empty registry preview marker")?;
                let activation_token = Uuid::new_v4().to_string();
                self.active_generation = ActiveGenerationIdentity {
                    candidate_id: preview_id.to_owned(),
                    build_id: expected_build_id.to_owned(),
                    activation_token: activation_token.clone(),
                    renderer_executable: self.active_generation.renderer_executable.clone(),
                };
                return Ok((
                    preview_id.to_owned(),
                    expected_build_id.to_owned(),
                    activation_token,
                ));
            }
            // The preview changes the generation's own entries; what the
            // person installed is laid over the result as over any other.
            let generation_catalog = merge_repository_catalog_changes(
                &self.generation_repository_catalog,
                &worktree_catalog,
                &replacements.applications,
                removed,
            )?;
            let (repository_catalog, laid) = lay_scoped_user_applications(
                &generation_catalog,
                &self.user_applications.entries,
                &self.wayland.desktop.manifest,
                &suppression,
                &self.user_applications.listing,
            );
            let mut candidate_registry = UnactivatedApplicationRegistry::new(
                prepare_application_registry_update(ApplicationRegistryUpdate {
                    manifest: &self.wayland.desktop.manifest,
                    repository_catalog: &generation_catalog,
                    replacements: &replacements.applications,
                    replacement_build_ids: Some(&replacements.build_ids),
                    replacement_expected_build_ids: Some(replacement_build_ids),
                    replacement_origin: BundledApplicationOrigin::ReusableSnapshot,
                    current: &self.application_registry,
                    active_directory: &self.application_host.active_directory,
                    session: &self.application_session,
                    deadline: Some(&deadline),
                })
                .context("prepare direct application registry update")?,
            );
            for identifier in scoped.keys() {
                if removed.contains(identifier) {
                    ensure!(
                        !repository_catalog
                            .applications
                            .iter()
                            .any(|app| &app.id == identifier),
                        "scoped removal {identifier:?} is still in the effective catalog"
                    );
                } else {
                    let requested = generation_catalog
                        .applications
                        .iter()
                        .find(|app| &app.id == identifier)
                        .context("scoped preview application is not in its generation catalog")?;
                    ensure!(
                        repository_catalog
                            .applications
                            .iter()
                            .find(|app| &app.id == identifier)
                            == Some(requested),
                        "another installed application hides scoped preview {identifier:?}"
                    );
                    ensure!(
                        candidate_registry
                            .get_mut()
                            .applications
                            .get(identifier)
                            .and_then(|app| app.build_id.as_ref())
                            == replacement_build_ids.get(identifier),
                        "scoped preview {identifier:?} has the wrong executable build"
                    );
                }
            }
            self.lay_user_applications_into(
                &mut candidate_registry,
                &laid,
                &self.wayland.desktop.manifest,
                &deadline,
            )?;
            let activated = self.activate_prepared_repository_catalog_only(
                &target,
                preview_id.to_owned(),
                LaidRepositoryCatalog {
                    generation: generation_catalog,
                    repository: repository_catalog,
                    laid,
                },
                candidate_registry,
                &deadline,
            )?;
            self.repository_preview_suppression = suppression;
            Ok(activated)
        })();
        self.generation_reload_response(&target, result)
    }

    /// Swaps bundled app executables off-loop without migrating the desktop worker, switching the
    /// registry pointer only after full preparation so failures leave the active registry and prior
    /// token intact. Affects future launches only (running apps keep their process and registry-dir
    /// lease); commits mint a token bound to registry, `request_id`, `expected_build_id`, and app
    /// IDs for `confirm_bundled_applications`.
    fn replace_prepared_bundled_application_executables(
        &mut self,
        request_id: &str,
        expected_build_id: &str,
        replacements: &BundledApplicationSnapshot,
    ) -> GenerationControlResponse {
        let result = (|| -> Result<(Vec<String>, String)> {
            let deadline = begin_generation_reload_transaction(&self.application_session)?;
            let mut candidate = UnactivatedApplicationRegistry::new(
                prepare_bundled_executable_replacement(BundledExecutableReplacement {
                    replacements: &replacements.applications,
                    replacement_build_ids: Some(&replacements.build_ids),
                    replacement_origin: BundledApplicationOrigin::ReusableSnapshot,
                    expected_build_id,
                    current: &self.application_registry,
                    active_directory: &self.application_host.active_directory,
                    session: &self.application_session,
                    deadline: Some(&deadline),
                })
                .context("prepare bundled application executable replacement")?,
            );
            // The catalog does not change, so the layer lies exactly where it
            // lay: laying it again over the same catalog lays it the same way.
            let (_, laid) = lay_scoped_user_applications(
                &self.generation_repository_catalog,
                &self.user_applications.entries,
                &self.wayland.desktop.manifest,
                &self.repository_preview_suppression,
                &self.user_applications.listing,
            );
            self.lay_user_applications_into(
                &mut candidate,
                &laid,
                &self.wayland.desktop.manifest,
                &deadline,
            )?;
            deadline.check("finish bundled application executable replacement")?;
            refresh_generation_reload_commit_watchdog(&self.application_session)?;

            let candidate = candidate.commit();
            let previous = self.install_application_registry(candidate);
            self.retire_application_registry(previous);
            let replaced = replacements
                .applications
                .keys()
                .cloned()
                .collect::<Vec<_>>();
            let activation_token = Uuid::new_v4().to_string();
            self.active_bundled_replacement = Some(ActiveBundledApplicationReplacement {
                request_id: request_id.to_owned(),
                build_id: expected_build_id.to_owned(),
                applications: replaced.clone(),
                activation_token: activation_token.clone(),
            });
            info!(
                event = "bundled_application_executables_replaced",
                request_id,
                build_id = expected_build_id,
                applications = replaced.len(),
                activation_token = %activation_token,
                registry = %self.application_registry.directory.display(),
                "future launches use the replacement executables; running applications keep their processes and old leases"
            );
            Ok((replaced, activation_token))
        })();
        self.bundled_application_replacement_response(request_id, expected_build_id, result)
    }

    /// Lays the layer this session holds over a registry just prepared from
    /// the generation's own entries, taking each layer executable over from
    /// the registry that is active now, where the broker already holds it.
    fn lay_user_applications_into(
        &self,
        candidate: &mut UnactivatedApplicationRegistry,
        laid: &LaidUserApplications,
        manifest: &GenerationManifest,
        deadline: &OperationDeadline,
    ) -> Result<()> {
        place_user_application_executables(
            candidate.get_mut(),
            &self.user_applications.entries,
            &self.application_registry.user_layer.executables,
            Some(deadline),
        )
        .context("place the user applications in the candidate registry")?;
        apply_laid_user_applications(
            candidate.get_mut(),
            &self.user_applications.entries,
            laid,
            manifest,
        )
    }

    /// Re-layers user apps against the current asset-repository list without modifying or copying
    /// the layer store (unlisted repos leave, re-listed ones return). Future launches use the
    /// updated registry while running apps keep their processes.
    pub(super) fn lay_user_applications_again(&mut self) -> Result<()> {
        let deadline = begin_generation_reload_transaction(&self.application_session)?;
        let manifest = self.wayland.desktop.manifest.clone();
        let (repository_catalog, laid) = lay_scoped_user_applications(
            &self.generation_repository_catalog,
            &self.user_applications.entries,
            &manifest,
            &self.repository_preview_suppression,
            &self.user_applications.listing,
        );
        let mut candidate = UnactivatedApplicationRegistry::new(
            prepare_generation_registry_copy(
                &self.application_registry,
                &self.application_host.active_directory,
                &self.application_session,
                Some(&deadline),
            )
            .context("prepare the registry for the listed user applications")?,
        );
        self.lay_user_applications_into(&mut candidate, &laid, &manifest, &deadline)?;
        let generation = self.generation_repository_catalog.clone();
        self.commit_repository_catalog_to_standing_desktop(
            LaidRepositoryCatalog {
                generation,
                repository: repository_catalog,
                laid,
            },
            candidate,
            &deadline,
        )
    }

    /// Commits a prepared user-app change: updates the standing desktop's catalog and switches the
    /// registry before promoting the prepared store to kept. Generation identity, worker, and
    /// running apps stay; only future launches of changed IDs use the new executable.
    fn apply_prepared_user_applications(
        &mut self,
        entries: BTreeMap<String, UserApplicationEntry>,
        sources: Option<&BundledApplicationSnapshot>,
        version: PreparedUserApplicationVersion,
        installed: &BTreeSet<String>,
    ) -> GenerationControlResponse {
        let result = (|| -> Result<()> {
            let deadline = begin_generation_reload_transaction(&self.application_session)?;
            let manifest = self.wayland.desktop.manifest.clone();
            let mut suppression = self.repository_preview_suppression.clone();
            suppression.retain(|id, _| {
                !installed.contains(id) && self.user_applications.entries.get(id) == entries.get(id)
            });
            let ends_preview = suppression != self.repository_preview_suppression;
            let (repository_catalog, laid) = lay_scoped_user_applications(
                &self.generation_repository_catalog,
                &entries,
                &manifest,
                &suppression,
                &self.user_applications.listing,
            );
            // Every entry the change installs that may not stand beside this
            // desktop's own applications, one line each, so the caller can
            // tell each of them why and install the rest.
            let refused = laid
                .refused
                .iter()
                .filter(|(identifier, _)| installed.contains(*identifier))
                .map(|(identifier, reason)| {
                    format!(
                        "user application {identifier:?} {REFUSED_BESIDE_OWN_APPLICATIONS}: {reason}"
                    )
                })
                .collect::<Vec<_>>();
            if !refused.is_empty() {
                bail!("{}", refused.join("\n"));
            }
            if let Some((identifier, reason)) = laid
                .set_aside
                .iter()
                .find(|(identifier, _)| installed.contains(*identifier))
            {
                bail!("user application {identifier:?} cannot be laid over this desktop: {reason}");
            }
            let mut candidate = UnactivatedApplicationRegistry::new(
                prepare_generation_registry_copy(
                    &self.application_registry,
                    &self.application_host.active_directory,
                    &self.application_session,
                    Some(&deadline),
                )
                .context("prepare the registry for the changed user applications")?,
            );
            let mut executables = self.application_registry.user_layer.executables.clone();
            if let Some(sources) = sources {
                executables.extend(sources.applications.clone());
            }
            place_user_application_executables(
                candidate.get_mut(),
                &entries,
                &executables,
                Some(&deadline),
            )
            .context("place the changed user applications in the registry")?;
            apply_laid_user_applications(candidate.get_mut(), &entries, &laid, &manifest)?;
            let generation = self.generation_repository_catalog.clone();
            self.commit_repository_catalog_to_standing_desktop(
                LaidRepositoryCatalog {
                    generation,
                    repository: repository_catalog,
                    laid,
                },
                candidate,
                &deadline,
            )?;
            // Rotate activation_token immediately after registry commit so a later failure cannot
            // reuse the old preview token.
            self.repository_preview_suppression = suppression;
            if ends_preview {
                self.active_generation.activation_token = Uuid::new_v4().to_string();
            }
            let replaced = self.user_applications.executables().map(str::to_owned);
            match version.commit(replaced.clone()) {
                Ok(kept) => {
                    self.user_applications.adopt(entries, Some(kept));
                    info!(
                        event = "user_applications_changed",
                        applications = self.user_applications.entries.len(),
                        installed = installed.len(),
                        "future launches start the changed user applications; running applications keep their processes"
                    );
                    Ok(())
                }
                Err(error) => {
                    self.user_applications.adopt(entries, replaced);
                    Err(error).context(
                        "the user application change is in effect for this session, but could not be kept for the next one",
                    )
                }
            }
        })();
        self.user_application_response(result)
    }

    fn user_application_response(&self, result: Result<()>) -> GenerationControlResponse {
        match result {
            Ok(()) => GenerationControlResponse::UserApplications {
                version: GENERATION_CONTROL_VERSION,
                applications: self
                    .user_applications
                    .summary(&self.application_registry, |id| {
                        self.repository_preview_suppression.contains_key(id)
                    }),
            },
            Err(error) => {
                error!(
                    event = "user_application_change_failed",
                    error = %format_args!("{error:#}"),
                    "the user application request failed"
                );
                GenerationControlResponse::rejected(format!("{error:#}"))
            }
        }
    }

    fn bundled_application_replacement_response(
        &self,
        request_id: &str,
        expected_build_id: &str,
        result: Result<(Vec<String>, String)>,
    ) -> GenerationControlResponse {
        match result {
            Ok((applications, activation_token)) => {
                GenerationControlResponse::ApplicationsReplaced {
                    version: GENERATION_CONTROL_VERSION,
                    request_id: request_id.to_owned(),
                    build_id: expected_build_id.to_owned(),
                    applications,
                    activation_token,
                }
            }
            Err(error) => {
                error!(
                    event = "bundled_application_replacement_failed",
                    error = %format_args!("{error:#}"),
                    request_id,
                    "the active application registry, the desktop generation, every running application, and every client remain"
                );
                GenerationControlResponse::rejected(format!("{error:#}"))
            }
        }
    }

    fn generation_reload_response(
        &mut self,
        target: &GenerationTarget,
        result: Result<(String, String, String)>,
    ) -> GenerationControlResponse {
        match result {
            Ok((candidate_id, build_id, activation_token)) => {
                GenerationControlResponse::Activated {
                    version: GENERATION_CONTROL_VERSION,
                    candidate_id,
                    build_id,
                    activation_token,
                }
            }
            Err(error) => {
                self.abort_all_render_daemon_candidates();
                // A failed reload is still a sensitive-state boundary: withdraw any service prompts
                // that arrived during async candidate preparation before reporting the old
                // generation remains active.
                self.close_active_desktop_service_requests();
                error!(
                    event = "desktop_reload_failed",
                    error = %format_args!("{error:#}"),
                    active_pid = self.wayland.desktop.pid(),
                    active_build_id = %self.wayland.desktop.manifest.build_id,
                    target = ?target,
                    "the active desktop worker, application registry, and every client remain; any input-policy rollback failure is reported explicitly"
                );
                GenerationControlResponse::rejected(format!("{error:#}"))
            }
        }
    }

    fn try_reload_desktop_generation(
        &mut self,
        target: &GenerationTarget,
        prepared: PreparedCandidate,
        deadline: &OperationDeadline,
    ) -> Result<(String, String, String)> {
        let (snapshot, warmed) = match prepared {
            PreparedCandidate::Cold(snapshot) => (*snapshot, None),
            PreparedCandidate::Warm(warmed) => {
                let WarmedCandidate {
                    snapshot,
                    repository_catalog,
                    worker,
                } = *warmed;
                (snapshot, Some((repository_catalog, worker)))
            }
        };
        // A hardware trial never spans a possibly slow generation replacement.
        self.revert_display_trial(DisplayChangeOutcome::Reverted);
        // Must withdraw service requests before snapshotting (async prep may have admitted new
        // ones).
        self.close_active_desktop_service_requests();
        self.update_desktop_environment();
        let before = self.desktop_snapshot_for_restore()?;
        let old_pid = self.wayland.desktop.pid();
        let old_build_id = self.wayland.desktop.manifest.build_id.clone();
        info!(
            event = "desktop_reload_started",
            old_pid,
            old_build_id = %old_build_id,
            candidate_id = %snapshot.candidate_id,
            candidate = %snapshot.desktop.display(),
            target = ?target,
            windows = before.windows.len()
        );

        // A full reload's candidate was started and restored off the loop;
        // a catalog-only one keeps the standing worker and starts nothing.
        let Some((repository_catalog, mut candidate)) = warmed else {
            // The generation's own catalog. What the person installed is
            // laid over it, before the standing worker is handed either.
            let repository_catalog = read_repository_catalog(
                &snapshot.applications,
                BundledApplicationOrigin::ReusableSnapshot,
                &self.application_host.active_directory,
                &self.application_session,
                Some(deadline),
            )?;
            ensure!(
                self.can_activate_repository_catalog_only(&snapshot),
                "the candidate generation was not prepared before the reload's commit"
            );
            return self.activate_repository_catalog_only(
                target,
                snapshot,
                repository_catalog,
                deadline,
            );
        };
        // Re-lays user apps over the catalog and restores the already-warmed candidate again
        // against current state so changes during async warmup reach it; this prepares nothing new,
        // so it fits the short commit transaction.
        let (laid_catalog, laid) = lay_user_applications(
            &repository_catalog,
            &listed_user_applications(
                &self.user_applications.entries,
                &self.user_applications.listing,
            ),
            &candidate.manifest,
            &self.user_applications.listing,
        );
        let mut candidate_state = before.clone();
        candidate_state.repository_catalog_id = repository_catalog_identity(&laid_catalog);
        candidate.expect_runtime_export_epoch(self.wayland.desktop.runtime_export_epoch());
        let migrated =
            candidate.restore_with_deadline(&candidate_state, &laid_catalog, Some(deadline))?;
        let migrated = self
            .prepare_gpu_migration(&candidate_state, migrated)
            .context("validate candidate state migration")?;
        self.validate_restored_held_desktop(&before, &migrated)
            .context("validate candidate held desktop restoration")?;
        self.input
            .validate_pointer_policy(&mut self.session, candidate.manifest.policy.pointer)?;
        let mut candidate_registry = UnactivatedApplicationRegistry::new(
            prepare_snapshotted_application_registry(
                &candidate.manifest,
                &repository_catalog,
                &snapshot,
                &self.application_host.active_directory,
                &self.application_session,
                Some(deadline),
            )
            .context("validate and prepare candidate application registry")?,
        );
        self.lay_user_applications_into(
            &mut candidate_registry,
            &laid,
            &candidate.manifest,
            deadline,
        )?;
        deadline.check("finish generation reload preparation")?;
        refresh_generation_reload_commit_watchdog(&self.application_session)?;

        // Warmup-before-swap: stage candidate render daemons before mutating input or runtime
        // exports so failures roll back without disconnecting any Wayland client.
        let (staged_render_daemons, restarted_render_daemons) = self
            .stage_candidate_render_daemons(
                &snapshot.renderer_executable,
                snapshot.renderer_build_id.as_deref(),
            )
            .context("warm candidate render daemon before generation reload")?;

        let pointer_policy_before = self.wayland.desktop.manifest.policy.pointer;
        let pointer_before = match self.input.apply_pointer_policy_transactionally(
            &mut self.session,
            candidate.manifest.policy.pointer,
        ) {
            Ok(before) => before,
            Err(error) => {
                self.abort_staged_render_daemons(&staged_render_daemons);
                return Err(error).context("apply candidate pointer policy transactionally");
            }
        };
        if let Err(error) = self.apply_keyboard_if_changed(candidate.keyboard_after_restore()) {
            self.abort_staged_render_daemons(&staged_render_daemons);
            return match self.input.restore_pointer_device_settings(
                &mut self.session,
                pointer_before,
                pointer_policy_before,
            ) {
                Ok(()) => Err(error).context(
                    "candidate keyboard policy failed; exact pre-reload pointer settings were restored",
                ),
                Err(rollback) => Err(error).context(format!(
                    "candidate keyboard policy failed and exact pointer rollback also failed: {rollback:#}"
                )),
            };
        }
        if let Err(error) =
            self.prepare_held_desktop_transition(migrated.appearance.held_desktop_frame)
        {
            self.abort_staged_render_daemons(&staged_render_daemons);
            let _ = self
                .apply_keyboard_if_changed(&self.wayland.desktop.keyboard_after_restore().clone());
            let _ = self.input.restore_pointer_device_settings(
                &mut self.session,
                pointer_before,
                pointer_policy_before,
            );
            return Err(error).context("apply held desktop frame during generation reload");
        }
        if let Err(error) =
            candidate.commit_runtime_exports(self.wayland.desktop.runtime_export_epoch())
        {
            self.abort_staged_render_daemons(&staged_render_daemons);
            self.rollback_restored_held_desktop_transition();
            let keyboard = self
                .apply_keyboard_if_changed(&self.wayland.desktop.keyboard_after_restore().clone());
            let pointer = self.input.restore_pointer_device_settings(
                &mut self.session,
                pointer_before,
                pointer_policy_before,
            );
            keyboard.context("restore keyboard after failed runtime publication")?;
            pointer.context("restore pointer after failed runtime publication")?;
            return Err(error)
                .context("candidate runtime publication failed; input policy was restored");
        }
        let candidate_registry = candidate_registry.commit();
        self.wayland.set_local_text_input(None);
        self.apply_desktop_state(&migrated);
        self.wayland
            .set_local_text_input(candidate.text_input_after_restore());
        self.desktop_store.generation_restored();
        self.finish_held_desktop_response();
        self.wayland.desktop_error = None;
        self.wayland.desktop_failure_shape = None;
        self.desktop_generation_recovered_externally();

        let new_pid = candidate.pid();
        let new_build_id = repository_catalog.build_id.clone();
        let candidate_id = snapshot.candidate_id.clone();
        let activation_token = Uuid::new_v4().to_string();
        let mut previous = std::mem::replace(&mut self.wayland.desktop, candidate);
        let previous_registry = self.install_application_registry(candidate_registry);
        self.repository_catalog = laid_catalog;
        self.generation_repository_catalog = repository_catalog;
        log_set_aside_user_applications(&laid);
        let renderer_executable = snapshot.renderer_executable.clone();
        let previous_snapshot = self.active_generation_snapshot.replace(snapshot);
        self.repository_preview_suppression.clear();
        self.active_generation = ActiveGenerationIdentity {
            candidate_id: candidate_id.clone(),
            build_id: new_build_id.clone(),
            activation_token: activation_token.clone(),
            renderer_executable,
        };
        self.commit_staged_render_daemons(&staged_render_daemons);
        self.restart_render_daemons(&restarted_render_daemons);
        previous.stop();
        drop(previous_snapshot);
        self.retire_application_registry(previous_registry);
        self.restore_desktop_service_subscriptions();
        self.wayland.rearm_active_toplevel_drag();
        self.forward_pending_window_move();
        info!(
            event = "desktop_generation_activated",
            initial = false,
            old_pid,
            new_pid,
            old_build_id = %old_build_id,
            new_build_id = %new_build_id,
            candidate_id = %candidate_id,
            activation_token = %activation_token,
            target = ?target,
            windows = migrated.windows.len(),
            "desktop generation committed; broker resources and clients were preserved"
        );
        Ok((candidate_id, new_build_id, activation_token))
    }

    pub(super) fn active_renderer_executable(&self) -> &Path {
        &self.active_generation.renderer_executable
    }

    /// Warmup-before-swap step 1: starts candidate `seeddesk-renderer` daemons off-loop in parallel
    /// with candidate generation warmup; commit waits for both via
    /// `Self::render_daemon_candidates_warming`.
    fn start_candidate_render_daemon_warmups(
        &mut self,
        candidate_renderer_executable: &Path,
        candidate_renderer_build_id: Option<&str>,
    ) {
        let active = self.active_renderer_executable().to_path_buf();
        let requires = |active_build_id: Option<&str>| {
            candidate_requires_renderer_reload(
                &active,
                active_build_id,
                candidate_renderer_executable,
                candidate_renderer_build_id,
            )
        };
        rendering::daemon_host::reload::start_candidates(
            self.devices.iter_mut().filter_map(|(node, device)| {
                device.render_daemon.as_mut().map(|host| (*node, host))
            }),
            candidate_renderer_executable,
            requires,
        );
    }

    /// After commit, restarts each node's render daemon on the new generation's renderer instead of
    /// keeping or respawning the old one; a missing or failing renderer stays disabled on that
    /// device until a later generation brings a working one.
    fn restart_render_daemons(&mut self, nodes: &[DrmNode]) {
        let renderer = self.active_renderer_executable().to_path_buf();
        rendering::daemon_host::reload::restart(
            self.devices
                .iter_mut()
                .filter(|(node, _)| nodes.contains(node))
                .filter_map(|(node, device)| {
                    let given_up = &mut device.render_daemon_failed_binary;
                    device
                        .render_daemon
                        .as_mut()
                        .map(|host| (*node, host, given_up))
                }),
            &renderer,
            Path::is_file,
        );
    }

    fn render_daemon_candidates_warming(&self) -> bool {
        rendering::daemon_host::reload::candidates_warming(
            self.devices
                .values()
                .filter_map(DeviceRuntime::render_daemon),
        )
    }

    fn abort_all_render_daemon_candidates(&mut self) {
        let nodes: Vec<DrmNode> = self.devices.keys().copied().collect();
        self.abort_staged_render_daemons(&nodes);
    }

    /// Stages warmed candidate renderers (returning vblank-swap nodes vs post-commit-restart
    /// nodes). Rolls back all already-staged candidates on any failure so active renderers and
    /// Wayland clients stay uninterrupted.
    pub(super) fn stage_candidate_render_daemons(
        &mut self,
        candidate_renderer_executable: &Path,
        candidate_renderer_build_id: Option<&str>,
    ) -> Result<(Vec<DrmNode>, Vec<DrmNode>)> {
        let active = self.active_renderer_executable().to_path_buf();
        let requires = |active_build_id: Option<&str>| {
            candidate_requires_renderer_reload(
                &active,
                active_build_id,
                candidate_renderer_executable,
                candidate_renderer_build_id,
            )
        };
        match rendering::daemon_host::reload::stage(
            self.devices.iter_mut().filter_map(|(node, device)| {
                device.render_daemon.as_mut().map(|host| (*node, host))
            }),
            candidate_renderer_executable,
            requires,
        ) {
            Ok(commit) => Ok((commit.staged, commit.restarted)),
            Err(error) => {
                self.abort_all_render_daemon_candidates();
                Err(error)
            }
        }
    }

    pub(super) fn abort_staged_render_daemons(&mut self, nodes: &[DrmNode]) {
        for &node in nodes {
            if let Some(daemon) = self.render_daemon_mut(node) {
                daemon.abort_candidate_reload();
            }
        }
    }

    /// Commits staged render daemons atomically on vblank: devices with a page
    /// flip in flight swap on the incoming `DrmEvent::VBlank` boundary inside
    /// `page_flip`, while idle devices commit immediately.
    pub(super) fn commit_staged_render_daemons(&mut self, nodes: &[DrmNode]) {
        for &node in nodes {
            if let Some(daemon) = self.render_daemon_mut(node) {
                daemon.release_staged_candidate();
            }
            let awaiting_flip = self.devices.get(&node).is_some_and(|device| {
                device
                    .surfaces
                    .values()
                    .any(|surface| surface.flip.is_awaiting_flip())
            });
            if awaiting_flip {
                info!(
                    event = "generation_render_daemon_deferred_to_vblank",
                    ?node,
                    "deferring render daemon atomic swap to next vblank completion"
                );
            } else {
                let _ = self.commit_staged_render_daemon_on_vblank(node);
            }
        }
    }

    /// Atomically swaps a staged candidate render daemon on `node` at a vblank
    /// boundary and drains the superseded daemon (`DrainAndExit`).
    pub(super) fn commit_staged_render_daemon_on_vblank(&mut self, node: DrmNode) -> bool {
        let Some(daemon) = self.render_daemon_mut(node) else {
            return false;
        };
        if !daemon.candidate_due() {
            return false;
        }
        match daemon.commit_candidate_on_vblank() {
            Ok(caps) => {
                info!(
                    event = "generation_render_daemon_committed_on_vblank",
                    ?node,
                    build_id = %caps.build_id,
                    backend = ?caps.backend,
                    transport = ?caps.transport,
                    total_hot_reloads = daemon.total_hot_reloads(),
                    "atomically committed warmed render daemon on vblank and drained previous daemon"
                );
                self.settle_world_wakes(node);
                true
            }
            Err(error) => {
                warn!(
                    event = "generation_render_daemon_vblank_commit_failed",
                    ?node,
                    error = %format_args!("{error:#}"),
                    "failed to commit staged render daemon on vblank; keeping active renderer alive"
                );
                daemon.abort_candidate_reload();
                false
            }
        }
    }

    /// The executables the active generation runs from, as
    /// [`compare_candidate_with_active`] measures a candidate against them.
    fn active_artifacts(&self) -> ActiveArtifacts {
        ActiveArtifacts {
            desktop: self.wayland.desktop.path.clone(),
            renderer_executable: self.active_generation.renderer_executable.clone(),
            bundled: self
                .wayland
                .desktop
                .manifest
                .applications
                .iter()
                .filter_map(|spec| {
                    let ApplicationSource::Bundled { artifact } = &spec.source else {
                        return None;
                    };
                    let active = self
                        .application_registry
                        .applications
                        .get(&spec.id)
                        .map(|active| active.executable.clone());
                    Some((spec.id.clone(), (artifact.clone(), active)))
                })
                .collect(),
        }
    }

    /// Returns whether the candidate can keep the standing worker and refresh only the catalog,
    /// using the snapshot worker's pre-comparison without disk I/O; valid only while the active
    /// generation matches the snapshot's baseline.
    fn can_activate_repository_catalog_only(&self, snapshot: &CandidateSnapshot) -> bool {
        if !desktop_worker_can_refresh_repository_catalog(
            self.wayland.desktop_error.is_some(),
            self.wayland.desktop.exchange_usable(),
        ) {
            return false;
        }
        let Some(comparison) = &snapshot.active_comparison else {
            return false;
        };
        if comparison.active != self.active_artifacts() {
            info!(
                event = "catalog_only_comparison_stale",
                candidate_id = %snapshot.candidate_id,
                "the active generation changed after the candidate was compared with it; \
                 the generation is activated in full"
            );
            return false;
        }
        comparison.same
    }

    fn activate_repository_catalog_only(
        &mut self,
        target: &GenerationTarget,
        snapshot: CandidateSnapshot,
        repository_catalog: RepositoryCatalog,
        deadline: &OperationDeadline,
    ) -> Result<(String, String, String)> {
        let (laid_catalog, laid) = lay_user_applications(
            &repository_catalog,
            &listed_user_applications(
                &self.user_applications.entries,
                &self.user_applications.listing,
            ),
            &self.wayland.desktop.manifest,
            &self.user_applications.listing,
        );
        let mut candidate_registry = UnactivatedApplicationRegistry::new(
            prepare_snapshotted_application_registry(
                &self.wayland.desktop.manifest,
                &repository_catalog,
                &snapshot,
                &self.application_host.active_directory,
                &self.application_session,
                Some(deadline),
            )
            .context("validate and prepare app-only application registry")?,
        );
        self.lay_user_applications_into(
            &mut candidate_registry,
            &laid,
            &self.wayland.desktop.manifest,
            deadline,
        )?;
        let candidate_id = snapshot.candidate_id.clone();
        // Safe to drop snapshot: app executables are retained by candidate_registry and catalog is
        // in memory.
        drop(snapshot);
        let activated = self.activate_prepared_repository_catalog_only(
            target,
            candidate_id,
            LaidRepositoryCatalog {
                generation: repository_catalog,
                repository: laid_catalog,
                laid,
            },
            candidate_registry,
            deadline,
        )?;
        self.repository_preview_suppression.clear();
        Ok(activated)
    }

    fn activate_prepared_repository_catalog_only(
        &mut self,
        target: &GenerationTarget,
        candidate_id: String,
        catalog: LaidRepositoryCatalog,
        candidate_registry: UnactivatedApplicationRegistry,
        deadline: &OperationDeadline,
    ) -> Result<(String, String, String)> {
        let old_build_id = self.active_generation.build_id.clone();
        self.commit_repository_catalog_to_standing_desktop(catalog, candidate_registry, deadline)?;
        let build_id = self.repository_catalog.build_id.clone();
        let activation_token = Uuid::new_v4().to_string();
        self.active_generation = ActiveGenerationIdentity {
            candidate_id: candidate_id.clone(),
            build_id: build_id.clone(),
            activation_token: activation_token.clone(),
            renderer_executable: self.active_generation.renderer_executable.clone(),
        };
        info!(
            event = "desktop_generation_activated",
            initial = false,
            repository_only = true,
            old_pid = self.wayland.desktop.pid(),
            new_pid = self.wayland.desktop.pid(),
            old_build_id = %old_build_id,
            desktop_build_id = %self.wayland.desktop.manifest.build_id,
            new_build_id = %build_id,
            candidate_id = %candidate_id,
            activation_token = %activation_token,
            target = ?target,
            applications = self.repository_catalog.applications.len(),
            "repository app catalog and future launch artifacts committed without replacing the desktop worker"
        );
        Ok((candidate_id, build_id, activation_token))
    }

    /// Updates the standing worker's repository catalog and switches the registry without replacing
    /// the worker, windows, or running apps. Caller owns updating active generation identity
    /// (app-only updates it; user-app layer keeps it).
    fn commit_repository_catalog_to_standing_desktop(
        &mut self,
        catalog: LaidRepositoryCatalog,
        candidate_registry: UnactivatedApplicationRegistry,
        deadline: &OperationDeadline,
    ) -> Result<()> {
        let LaidRepositoryCatalog {
            generation,
            repository: repository_catalog,
            laid,
        } = catalog;
        if !desktop_worker_can_refresh_repository_catalog(
            self.wayland.desktop_error.is_some(),
            self.wayland.desktop.exchange_usable(),
        ) {
            bail!(
                "the desktop is not available for an application catalog update; press Super+W to reload it"
            );
        }
        self.cancel_session_authentication();
        let before = self.desktop_snapshot_for_restore()?;
        let mut catalog_state = before.clone();
        catalog_state.repository_catalog_id = repository_catalog_identity(&repository_catalog);
        let attempted = self.wayland.desktop.restore_with_deadline(
            &catalog_state,
            &repository_catalog,
            Some(deadline),
        );
        let prepared = attempted.and_then(|migrated| {
            let migrated = self
                .prepare_gpu_migration(&catalog_state, migrated)
                .context("validate the application catalog refresh")?;
            self.validate_restored_held_desktop(&before, &migrated)
                .context("validate held desktop during application catalog refresh")?;
            deadline.check("finish the application catalog refresh")?;
            refresh_generation_reload_commit_watchdog(&self.application_session)?;
            Ok(migrated)
        });
        let migrated = match prepared {
            Ok(migrated) => migrated,
            Err(error) => {
                if !self.wayland.desktop.exchange_usable() {
                    let failure = format!("{error:#}");
                    self.wayland.desktop_error = Some(failure);
                    self.wayland.desktop_failure_shape = Some(describe_desktop_shape(&before));
                    return Err(error).context(
                        "the application catalog update stopped receiving reliable desktop answers; press Super+W to reload the desktop",
                    );
                }
                // Rollback worker to active catalog (safe only after a complete decoded response
                // boundary).
                let rollback = self
                    .wayland
                    .desktop
                    .restore(&before, &self.repository_catalog)
                    .and_then(|rolled_back| self.prepare_gpu_migration(&before, rolled_back));
                return match rollback {
                    Ok(_) => Err(error).context(
                        "the application catalog update failed; the standing desktop catalog was restored",
                    ),
                    Err(rollback) => {
                        self.wayland.desktop_error = Some(format!("{rollback:#}"));
                        self.wayland.desktop_failure_shape = Some(describe_desktop_shape(&before));
                        Err(error).context(format!(
                            "the application catalog update failed and restoring the standing desktop catalog also failed: {rollback:#}"
                        ))
                    }
                };
            }
        };

        self.apply_keyboard_if_changed(&self.wayland.desktop.keyboard_after_restore().clone())?;
        let candidate_registry = candidate_registry.commit();
        self.prepare_held_desktop_transition(migrated.appearance.held_desktop_frame)
            .context("apply held desktop frame during application catalog refresh")?;
        self.wayland.set_local_text_input(None);
        self.apply_desktop_state(&migrated);
        self.wayland
            .set_local_text_input(self.wayland.desktop.text_input_after_restore());
        self.desktop_store.generation_restored();
        self.finish_held_desktop_response();
        self.wayland.desktop_error = None;
        self.wayland.desktop_failure_shape = None;
        self.desktop_generation_recovered_externally();
        let previous_registry = self.install_application_registry(candidate_registry);
        self.repository_catalog = repository_catalog;
        self.generation_repository_catalog = generation;
        log_set_aside_user_applications(&laid);
        self.retire_application_registry(previous_registry);
        self.wayland.rearm_active_toplevel_drag();
        self.forward_pending_window_move();
        Ok(())
    }

    pub(super) fn apply_keyboard_if_changed(&mut self, policy: &KeyboardPolicy) -> Result<()> {
        if self.wayland.desktop_keyboard.policy.as_ref() == Some(policy) {
            return Ok(());
        }
        self.apply_keyboard(policy)
    }

    /// Compiles and applies a keyboard policy (from manifest activation or
    /// `DesktopAction::ConfigureKeyboard`). Compiling before touching the Smithay seat ensures
    /// invalid keymaps leave the keyboard unchanged.
    pub(super) fn apply_keyboard(&mut self, keyboard_policy: &KeyboardPolicy) -> Result<()> {
        validate_xkb_keyboard(keyboard_policy)?;
        // Early-return preserves active group, held modifiers, and map_epoch on reload.
        if self.wayland.desktop_keyboard.policy.as_ref() == Some(keyboard_policy) {
            return Ok(());
        }
        self.retire_virtual_input();
        let (repeat_delay, repeat_rate) = wayland_repeat_info(keyboard_policy.repeat)?;
        let keyboard = self.wayland.keyboard.clone();

        // Must not replace seat capability: clients may leak repeat event sources on keyboard
        // destroy/recreate; update keymap in place.
        keyboard
            .set_xkb_config(
                &mut self.wayland,
                XkbConfig {
                    rules: &keyboard_policy.rules,
                    model: &keyboard_policy.model,
                    layout: &keyboard_policy.layout,
                    variant: &keyboard_policy.variant,
                    options: Some(keyboard_policy.options.clone()),
                },
            )
            .context("activate generation keyboard keymap")?;
        keyboard.change_repeat_info(repeat_rate, repeat_delay);
        self.wayland.desktop_keyboard.policy = Some(keyboard_policy.clone());
        self.wayland.refresh_keyboard_group_count();
        let modifiers = keyboard.modifier_state();
        self.wayland.desktop_keyboard.group = modifiers.serialized.layout_effective;
        self.wayland.desktop_keyboard.num_lock = modifiers.num_lock;
        self.wayland.desktop_keyboard.caps_lock = modifiers.caps_lock;
        self.wayland.desktop_keyboard.other_modifiers =
            modifiers.iso_level3_shift || modifiers.iso_level5_shift;
        self.wayland.desktop_keyboard.epoch = self.wayland.desktop_keyboard.epoch.wrapping_add(1);
        self.wayland.desktop_keyboard.map_epoch =
            self.wayland.desktop_keyboard.map_epoch.wrapping_add(1);
        // Kept keys are codes of the keymap they were typed on.
        self.wayland
            .discard_keyboard_hold(keyboard_hold::HoldDiscard::KeyboardChanged);
        self.wayland.keyboard_repeat = (repeat_delay, repeat_rate);
        let map = self.wayland.keyboard_map(&keyboard);
        let contexts = self.wayland.window_context_keyboards();
        for context in contexts {
            context.set_keymap_from_string(&mut self.wayland, map.clone())?;
            context.change_repeat_info(repeat_rate, repeat_delay);
        }
        self.wayland.synchronize_window_keyboard_maps(&map)?;
        info!(
            event = "keyboard_policy_applied",
            layout = %keyboard_policy.layout,
            variant = %keyboard_policy.variant,
            model = %keyboard_policy.model,
            repeat_enabled = repeat_rate > 0,
            repeat_delay_millis = repeat_delay,
            repeat_rate_hz = repeat_rate
        );
        Ok(())
    }

    /// Adopts a restored desktop state from a synchronous exchange against an immediate snapshot,
    /// paying the round-trip owed to arriving/changing client surfaces here rather than in
    /// `Runtime::snapshot_for_desktop_request`.
    pub(super) fn apply_desktop_state(&mut self, state: &DesktopState) {
        self.apply_desktop_state_with_preferences(state, &mut PreparedPreferenceWrite::untagged());
        self.wayland.inlays_changed = false;
        self.wayland.desktop_tools.changed = false;
        self.wayland.open_path_links_changed = false;
        self.wayland.windows_changed = false;
    }

    pub(super) fn apply_desktop_state_with_preferences(
        &mut self,
        state: &DesktopState,
        preferences: &mut PreparedPreferenceWrite,
    ) {
        self.apply_desktop_state_with_resources(
            state,
            &[],
            preferences,
            &mut PreparedExecutableResponse::empty(),
        );
    }

    /// Adopts `state`; `drawn_unseen` lists windows mapped after the snapshot was taken (see
    /// `Runtime::answer_against_current_desktop`), whereas a restore saw every window it carries.
    pub(super) fn apply_desktop_state_with_resources(
        &mut self,
        state: &DesktopState,
        drawn_unseen: &[u64],
        preferences: &mut PreparedPreferenceWrite,
        executables: &mut PreparedExecutableResponse,
    ) {
        // Read before an Exclusive answer clears it below.
        let protection_standing = self.wayland.desktop_power.lock_required;
        if state.appearance.scene_plane != self.wayland.desktop_appearance.scene_plane
            || state.appearance.lock_screen != self.wayland.desktop_appearance.lock_screen
        {
            self.cancel_direct_input(
                None,
                crate::desktop_protocol::InputCancelReason::ProtectionChanged,
            );
            self.input_routing.shell = Default::default();
        }
        // Only Exclusive (not Modal overlays like remote-input indicator) ends an unchanged key
        // lease.
        if state.focused_window != self.wayland.focused_window
            || state.appearance.lock_screen != self.wayland.desktop_appearance.lock_screen
            || (state.appearance.scene_plane == ScenePlane::Exclusive)
                != (self.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive)
        {
            self.retire_virtual_input();
        }
        if self.wayland.desktop_power.lock_required {
            if state.appearance.scene_plane != ScenePlane::Exclusive
                || state.focused_window.is_some()
            {
                preferences.reject(
                    &self.desktop_store,
                    "The screen must finish locking before these preferences can be saved.",
                );
                return;
            }
            self.wayland.desktop_power.lock_required = false;
        }
        // Locking ends all third-party screen copies and revokes startup/live inputs across key,
        // event, and restore paths (protected prompts only pause copies; consent prompts aren't in
        // `capture_scene` so they end none).
        if state.appearance.lock_screen && !self.wayland.desktop_appearance.lock_screen {
            self.wayland.stop_all_screen_copies();
            // Must run before the trailing draw, where queueing a lock frame clears each display's
            // grace flag.
            if !protection_standing {
                self.arm_lock_frame_grace();
            }
        }
        if state.appearance.lock_screen {
            self.close_capture_sources_before_exclusive();
        }
        let persistence_allowed = self.display_trial.is_none() && self.display_save.is_none();
        // Diffs every field read by `render` so only outputs whose composed frame changed redraw;
        // pointer, cursor, and scene localize per output, while rare background/window-stack
        // changes redraw all outputs.
        let previous_pointer = self.model.pointer();
        let previous_client_cursor = self
            .wayland
            .visible_client_cursor_surface_snapshot_at(previous_pointer);
        let previous_windows = self.wayland.window_render_signature();
        let previous_inlays = self.wayland.inlay_render_signature();
        let previous_idle_inhibitors = self.wayland.idle_inhibitors();
        // Parts of the scene are adopted ahead of the rest below.
        let previous_world_theme = self.wayland.world_theme();
        let previous_gpu = &self.wayland.desktop_appearance.gpu_scene;
        let next_gpu = &state.appearance.gpu_scene;
        let gpu_changed = previous_gpu != next_gpu;
        let scene_art_gpu_changed = previous_gpu.scene != next_gpu.scene
            || previous_gpu.scene_boxes != next_gpu.scene_boxes
            || previous_gpu.scene_decorations != next_gpu.scene_decorations
            || previous_gpu.scene_backdrops != next_gpu.scene_backdrops
            || previous_gpu.scene_presentations != next_gpu.scene_presentations;
        let capture_art_gpu_changed = previous_gpu.capture != next_gpu.capture
            || previous_gpu.capture_boxes != next_gpu.capture_boxes
            || previous_gpu.capture_backdrops != next_gpu.capture_backdrops
            || previous_gpu.capture_presentations != next_gpu.capture_presentations;
        let background_gpu_changed = previous_gpu.background != next_gpu.background
            || previous_gpu.effect != next_gpu.effect
            || previous_gpu.background_program != next_gpu.background_program
            || previous_gpu.theme_hint != next_gpu.theme_hint;
        let particles_changed = previous_gpu.particles != next_gpu.particles
            || previous_gpu.custom_particle_sprites != next_gpu.custom_particle_sprites;
        let retained_changed = previous_gpu.retained_scene != next_gpu.retained_scene;
        // The theme's module is told of chrome slots and bar controls on the next frame of the
        // displays they stand on, which may draw nothing else new.
        let chrome_changed = previous_gpu.chrome_slots != next_gpu.chrome_slots
            || previous_gpu.control_impulses != next_gpu.control_impulses;
        // A transform or a presentation that changed moves something drawn
        // over every display it crosses, which the solids alone may not show.
        let presentations_changed = previous_gpu.windows != next_gpu.windows
            || previous_gpu.scene_presentations != next_gpu.scene_presentations
            || previous_gpu.capture_presentations != next_gpu.capture_presentations;
        let previous_zoom_anchor = self.wayland.desktop_appearance.zoom_anchor;
        let magnification_changed = previous_zoom_anchor != state.appearance.zoom_anchor
            || self.wayland.desktop_appearance.zoom_percent != state.appearance.zoom_percent;
        let color_changed =
            self.wayland.desktop_appearance.output_colors != state.appearance.output_colors;
        let background_changed = background_gpu_changed
            || scene_art_gpu_changed
            || particles_changed
            || retained_changed
            || self.wayland.desktop_appearance.background_rgba != state.appearance.background_rgba;
        let foreground_changed =
            self.wayland.desktop_appearance.foreground != state.appearance.foreground;
        let overlay_changed = self.wayland.desktop_appearance.decorative_overlay
            != state.appearance.decorative_overlay;
        let previous_overlay = if overlay_changed {
            Some(self.wayland.desktop_appearance.decorative_overlay.clone())
        } else {
            None
        };
        let unmagnified_changed =
            self.wayland.desktop_appearance.unmagnified != state.appearance.unmagnified;
        let scene_plane_changed =
            self.wayland.desktop_appearance.scene_plane != state.appearance.scene_plane;
        let scene_layer_changed = foreground_changed || scene_plane_changed;
        let held_desktop_changed = self.wayland.desktop_appearance.held_desktop_frame
            != state.appearance.held_desktop_frame;
        // A cursor shape change only affects the display holding the hotspot, and the renderer
        // derives the dirty patch from the runs so cursor animations redraw only around the
        // pointer.
        let cursor_changed = self.wayland.desktop_appearance.cursor != state.appearance.cursor
            || self.wayland.desktop_appearance.cursor_swing != state.appearance.cursor_swing
            || self.wayland.desktop_appearance.cursor_companion
                != state.appearance.cursor_companion
            || self.wayland.desktop_appearance.cursor_presentation
                != state.appearance.cursor_presentation;
        performance::recorder().count(
            Counter::SceneElements,
            (state.scene.len() + state.scene_rasters.len()) as u64,
        );
        let windows_span = performance::span(Phase::StateWindows);
        let migrated = state
            .windows
            .iter()
            .enumerate()
            .map(|(position, window)| (window.id, (position, window)))
            .collect::<HashMap<_, _>>();
        for window in &mut self.wayland.windows {
            if !window.shell.alive() {
                continue;
            }
            let Some((_, state)) = migrated.get(&window.id).copied() else {
                continue;
            };
            if window.rectangle != state.rectangle {
                // Which sides the new rectangle holds still is decided here,
                // against the one it replaces, because this is the only place
                // that sees both.
                window.anchor = window_anchor(window.rectangle, state.rectangle, window.anchor);
            }
            // Client geometry excludes broker/title-bar chrome (so chrome-inset changes resize the
            // client asynchronously), while fitted windows report the fit declaration's own or
            // declared size at the displayed corner.
            let held = window.client_geometry();
            let held_states = window.client_states();
            // Restore XWM WM_STATE before synchronize_window_focus sends FocusIn or WM_TAKE_FOCUS,
            // which minimized clients can ignore.
            if window.presentation.minimized != state.presentation.minimized {
                window.shell.declare_minimized(state.presentation.minimized);
            }
            window.mapped = state.mapped;
            window.rectangle = state.rectangle;
            window.presentation = state.presentation;
            let client = window.client_geometry();
            // Batches maximized/fullscreen/activation xdg-shell states into the same pending
            // configure sent by `synchronize_window_focus` below; fitted windows suppress both
            // states, so toggling fit updates client states too.
            let states = window.client_states();
            if states.maximized != held_states.maximized {
                window.shell.declare_maximized(states.maximized);
            }
            if states.fullscreen != held_states.fullscreen {
                window.shell.declare_fullscreen(states.fullscreen);
            }
            // Suppresses size configures while `awaiting_client_size` so a client that has not yet
            // reported its size isn't echoed the broker's placeholder rectangle or title-bar inset.
            if client != held && !window.awaiting_client_size {
                window.declare_client_geometry(None);
            }
        }
        // The generation's window sequence is its declared stacking order,
        // bottom to top. The stable sort keeps windows the generation has not
        // observed yet in their newest-on-top broker slots.
        self.wayland.windows.sort_by_key(|window| {
            migrated
                .get(&window.id)
                .map_or(usize::MAX, |(position, _)| *position)
        });
        // Before the focus it may be delivered by: a hold withdrawn in the same
        // answer that focuses its window is a hold the generation gave up.
        self.wayland.declare_keyboard_hold(state.keyboard_hold);
        self.wayland
            .declare_pointer_claims(&state.claimed_pointer_buttons, state.pointer_hold);
        self.wayland
            .claimed_swipe_fingers
            .clone_from(&state.claimed_swipe_fingers);
        let pointer_borrowing_changed = self.wayland.pointer_borrowed != state.pointer_borrowed;
        self.wayland.pointer_borrowed = state.pointer_borrowed;
        self.adopt_input_access(state.input_access);
        self.wayland
            .desktop_appearance
            .gpu_scene
            .clone_from(&state.appearance.gpu_scene);
        self.wayland
            .keep_control_impulses(&state.appearance.gpu_scene.control_impulses);
        if gpu_changed
            && state
                .appearance
                .gpu_scene
                .windows
                .iter()
                .any(|value| !value.is_identity())
        {
            // Smithay retains active touch/pointer surfaces until lift; cancel before animations
            // move targets elsewhere.
            self.cancel_direct_input(
                None,
                crate::desktop_protocol::InputCancelReason::TargetChanged,
            );
        }
        // A panel holds the keyboard only while the answer names one the
        // broker still has; one withdrawn since leaves the window's focus.
        self.wayland.focused_layer_surface = state.focused_layer_surface.filter(|id| {
            self.wayland
                .inlays
                .iter()
                .any(|inlay| inlay.id == *id && inlay.layer.is_some())
        });
        self.wayland.synchronize_window_focus(state.focused_window);
        self.wayland.adopt_keyboard_delivery(
            state.keyboard_delivery,
            self.pressed_keys.values().all(HashSet::is_empty)
                && self.wayland.keyboard.pressed_keys().is_empty()
                && !self.wayland.keyboard.has_forwarded_keys()
                && !self.desktop_work.keys_queued(),
        );
        self.refresh_delivery_routing();
        // Matches layer/inlay placements by offer ID rather than position because offers may be
        // withdrawn or added while the generation answers; newly offered surfaces wait for the next
        // answer.
        for inlay in &mut self.wayland.inlays {
            let placement = if inlay.layer.is_some() {
                state
                    .layer_surfaces
                    .iter()
                    .find(|migrated| migrated.id == inlay.id)
                    .map(|migrated| migrated.placement)
            } else {
                state
                    .inlays
                    .iter()
                    .find(|migrated| migrated.id == inlay.id)
                    .map(|migrated| migrated.placement)
            };
            if let Some(placement) = placement {
                if placement != inlay.placement {
                    for changed in [inlay.placement, placement].into_iter().flatten() {
                        self.wayland.redraw_requested.region(changed);
                    }
                }
                inlay.placement = placement;
                inlay.configure();
            }
        }
        // Windows mapped during the generation's async turn (`drawn_unseen`) stay
        // `awaiting_placement` until the next answer places them, avoiding showing them at the
        // initial position and jumping.
        let mut shown = false;
        for window in &mut self.wayland.windows {
            if window.awaiting_placement
                && !drawn_unseen.contains(&window.id)
                && migrated
                    .get(&window.id)
                    .is_some_and(|(_, answered)| answered.mapped)
            {
                window.awaiting_placement = false;
                // Unless its client took its content away again meanwhile.
                if window.mapped {
                    window.record_shown();
                    shown = true;
                }
            }
        }
        // Sync X11 stacking after newly placed windows are shown (unshown windows stack behind) so
        // X server pointer hit-testing matches.
        self.wayland.synchronize_x11_stacking();
        // The focus above was applied while these windows were still held
        // back, too early for the keys kept for a launched one. It can hear
        // them now, before a later answer withdraws the hold that kept them.
        if shown {
            let focused_window = self.wayland.focused_window;
            self.wayland.deliver_keyboard_hold(focused_window);
        }
        drop(windows_span);
        let x_settings_changed =
            self.wayland.desktop_appearance.x_settings != state.appearance.x_settings;
        let x_resources_changed =
            self.wayland.desktop_appearance.x_resources != state.appearance.x_resources;
        if x_settings_changed || x_resources_changed {
            let pass = self.begin_x_server_pass();
            if x_settings_changed {
                publish_xwayland_updates(
                    &mut self.wayland.xwayland,
                    pass.as_ref(),
                    "xwayland_settings_unpublished",
                    "this application's X11 windows could not receive current desktop settings",
                    |instance| publish_x_settings(instance, &state.appearance.x_settings),
                );
            }
            if x_resources_changed {
                publish_xwayland_updates(
                    &mut self.wayland.xwayland,
                    pass.as_ref(),
                    "xwayland_resources_unpublished",
                    "this application's X11 programs could not receive the desktop's cursor size",
                    |instance| publish_x_resources(instance, &state.appearance.x_resources),
                );
            }
        }
        if state.appearance.lock_screen {
            self.recovery_lock.set_locked(true);
        }
        if state.appearance.lock_screen || state.appearance.credential_prompt {
            performance::recorder().set_private_input(true);
        }
        if color_changed
            || self.sorted_surface_keys().iter().any(|key| {
                self.surface(*key)
                    .is_some_and(|s| s.physical.is_some() && s.output_color.observation.is_none())
            })
        {
            self.adopt_output_colors(
                &state.appearance.output_colors,
                self.wayland
                    .state_revision
                    .max(state.revision)
                    .saturating_add(1),
            );
        }
        if cursor_changed {
            // The drawing a swinging pointer was last drawn in is of the
            // cursor it is replacing.
            self.wayland.cursor_swing.declaration_changed();
        }
        self.wayland.desktop_appearance = state.appearance.clone();
        if previous_world_theme != self.wayland.world_theme() || !self.wayland.world_audio_allowed()
        {
            self.drop_queued_world_voices();
        }
        self.cursor_fun_adopted();
        {
            let plane = match self.wayland.desktop_appearance.scene_plane {
                ScenePlane::Exclusive => {
                    seeddesk_core::renderer_protocol::ScenePlaneKind::Exclusive
                }
                ScenePlane::Chrome | ScenePlane::Modal | ScenePlane::Inspection => {
                    seeddesk_core::renderer_protocol::ScenePlaneKind::Normal
                }
            };
            // A stream whose queue overflowed dropped its deltas; the desktop
            // is asked for a fresh full reset and woken to send it, since an
            // idle one would otherwise never answer.
            let visible_overflowed = self
                .wayland
                .desktop_appearance
                .gpu_scene
                .retained_scene
                .as_ref()
                .is_some_and(|payload| {
                    self.wayland
                        .retained_scene_history
                        .record(plane, false, payload)
                });
            let capture_overflowed = self
                .wayland
                .desktop_appearance
                .gpu_scene
                .capture_retained_scene
                .as_ref()
                .is_some_and(|payload| {
                    self.wayland.retained_scene_history.record(
                        seeddesk_core::renderer_protocol::ScenePlaneKind::Normal,
                        true,
                        payload,
                    )
                });
            if visible_overflowed {
                self.request_visible_scene_reset();
            }
            if capture_overflowed {
                self.request_capture_scene_reset();
            }
        }
        self.arm_background_steps();
        // A transition the answer starts runs from this moment, and one it
        // goes on carrying from wherever it started.
        self.wayland.presentation_tracks.adopt(
            &self.wayland.desktop_appearance.gpu_scene,
            crate::clock::behaviour(),
        );
        self.wayland.refresh_input_method();
        self.recovery_lock.set_locked(
            self.wayland.desktop_appearance.lock_screen || self.wayland.desktop_power.lock_required,
        );
        self.sync_private_input();
        if previous_idle_inhibitors != self.wayland.idle_inhibitors() {
            self.wayland.idle_inhibitors_changed = true;
        }
        // Derived from the elements the broker is adopting rather than taken
        // on the generation's word, so what the next request names can never
        // be a composition the display is not showing.
        if state.scene_id != self.wayland.desktop_scene_id {
            self.wayland.desktop_scene_id =
                composition_identity(&state.scene, &state.scene_rasters);
        }
        if state.background_id != self.wayland.desktop_background_id {
            self.wayland.desktop_background_id =
                composition_identity(&state.background, &state.background_rasters);
        }
        if state.capture_scene_id != self.wayland.desktop_capture_scene_id {
            self.wayland.desktop_capture_scene_id =
                composition_identity(&state.capture_scene, &state.capture_scene_rasters);
        }
        // Bumps the broker's composition generation by comparing scene elements structurally rather
        // than trusting cross-process `scene_id` hashes, preventing hash collisions or drift from
        // making displays skip redrawing. Foreground and decorative overlay updates keep their own
        // revisions so pointer flair never forces displays to re-compose shell art.
        if scene_art_gpu_changed
            || scene_plane_changed
            || self.wayland.desktop_scene != state.scene
            || self.wayland.desktop_scene_rasters != state.scene_rasters
        {
            self.wayland.desktop_scene_revision =
                self.wayland.desktop_scene_revision.wrapping_add(1);
        }
        if foreground_changed {
            self.wayland.desktop_foreground_revision =
                self.wayland.desktop_foreground_revision.wrapping_add(1);
        }
        if overlay_changed {
            self.wayland.desktop_overlay_revision =
                self.wayland.desktop_overlay_revision.wrapping_add(1);
        }
        if self.wayland.desktop_background != state.background
            || self.wayland.desktop_background_rasters != state.background_rasters
        {
            self.wayland.desktop_background_revision =
                self.wayland.desktop_background_revision.wrapping_add(1);
        }
        if unmagnified_changed {
            self.wayland.desktop_unmagnified_revision =
                self.wayland.desktop_unmagnified_revision.wrapping_add(1);
        }
        if capture_art_gpu_changed
            || self.wayland.desktop_capture_scene != state.capture_scene
            || self.wayland.desktop_capture_scene_rasters != state.capture_scene_rasters
        {
            self.wayland.desktop_capture_scene_revision =
                self.wayland.desktop_capture_scene_revision.wrapping_add(1);
        }
        let previous_scene =
            std::mem::replace(&mut self.wayland.desktop_scene, state.scene.clone());
        let previous_scene_rasters = std::mem::replace(
            &mut self.wayland.desktop_scene_rasters,
            state.scene_rasters.clone(),
        );
        let previous_background = std::mem::replace(
            &mut self.wayland.desktop_background,
            state.background.clone(),
        );
        let previous_background_rasters = std::mem::replace(
            &mut self.wayland.desktop_background_rasters,
            state.background_rasters.clone(),
        );
        self.wayland
            .desktop_capture_scene
            .clone_from(&state.capture_scene);
        self.wayland
            .desktop_capture_scene_rasters
            .clone_from(&state.capture_scene_rasters);
        self.wayland.desktop_capture_scene_plane = state.capture_scene_plane;
        // Only this installed generation state acknowledges a delivered result.
        // Commit conditional custody before its automatic write or nested actions.
        executables.adopted_if_reserved(&self.executable_leases);
        self.synchronize_executable_snapshot();
        if persistence_allowed {
            preferences.commit_recovery(&mut self.desktop_store, &state.persistent_state);
        }
        preferences.adopted(&self.desktop_store, persistence_allowed);
        self.wayland
            .desktop_repository_catalog_id
            .clone_from(&state.repository_catalog_id);
        // The generation declares what outlives this session by changing this
        // value; every change of it goes to the store and nothing else does.
        if persistence_allowed && self.wayland.desktop_persistent_state != state.persistent_state {
            self.wayland
                .desktop_persistent_state
                .clone_from(&state.persistent_state);
            self.desktop_store
                .contents
                .generation
                .clone_from(&state.persistent_state);
            self.persist_desktop_store_for_response(
                "generation state",
                preferences,
                PreferenceWriteTrigger::Changed,
            );
        }
        let pointer_span = performance::span(Phase::StatePointer);
        // Routes pointer focus to the resolved pointer position (clamped to displays and refused if
        // a client holds pointer lock) rather than the requested coordinates, preventing
        // cursor-vs-click desync.
        let mut change = PointerRouteChange::DesktopMoved;
        if let Some(placed) =
            generation_pointer_placement(self.wayland.pointer_positions.generation, state.pointer)
        {
            if let Some(moved) = self.model.set_pointer_absolute(placed.x, placed.y) {
                self.wayland.pointer_positions.deliver(moved.current);
                change = PointerRouteChange::PointerMoved;
            }
        }
        self.wayland.synchronize_pointer_focus(0, change);
        // A pointer the desktop starts or stops borrowing is lent or given
        // back by the answer that says so, before any more of the hand's
        // motion is drained against the hold as it stood.
        if pointer_borrowing_changed {
            self.synchronize_pointer_constraint();
        }
        drop(pointer_span);
        // Never behind a revision the broker reached while the answer was
        // being worked out.
        self.wayland.state_revision = self
            .wayland
            .state_revision
            .max(state.revision)
            .saturating_add(1);
        // Every adopted state restates whether the desktop wants to be asked
        // again, so a desktop that stopped animating stops costing round trips
        // at the very round trip that stopped it.
        self.aim_desktop_wake(state.wake_after_micros);
        // Scopes `Phase::StateDamage` only to the damage decision; frame composition belongs to
        // `frame_render` so rendering cost isn't misattributed to scene comparison.
        let damage_span = performance::span(Phase::StateDamage);
        let pointer = self.model.pointer();
        let client_cursor_damage = previous_client_cursor
            .into_iter()
            .chain(
                self.wayland
                    .visible_client_cursor_surface_snapshot_at(pointer),
            )
            .map(|cursor| cursor.rectangle)
            .collect::<Vec<_>>();
        let client_surfaces_moved = previous_windows != self.wayland.window_render_signature()
            || previous_inlays != self.wayland.inlay_render_signature();
        if client_surfaces_moved {
            // A window or an inlay the generation moved may have crossed onto
            // a display with another render scale, and its client has to hear
            // that before it draws its next buffer.
            self.wayland.synchronize_surface_scales();
        }
        if background_changed
            || color_changed
            || scene_layer_changed
            || held_desktop_changed
            || client_surfaces_moved
            || presentations_changed
            || chrome_changed
        {
            self.damage_all_outputs();
        } else {
            self.damage_outputs(|output| {
                output_shows_pointer_move(output, previous_pointer, pointer)
                    || (magnification_changed
                        && previous_zoom_anchor
                            .into_iter()
                            .chain(state.appearance.zoom_anchor)
                            .any(|anchor| rectangles_intersect(anchor, output)))
                    || (unmagnified_changed
                        && (output.contains(pointer)
                            || previous_zoom_anchor
                                .into_iter()
                                .chain(state.appearance.zoom_anchor)
                                .any(|anchor| rectangles_intersect(anchor, output))))
                    || (cursor_changed && output.contains(pointer))
                    || client_cursor_damage
                        .iter()
                        .any(|cursor| rectangles_intersect(*cursor, output))
                    || previous_overlay.as_ref().is_some_and(|before| {
                        output_decorative_overlay_changed(
                            before,
                            &state.appearance.decorative_overlay,
                            output,
                        )
                    })
                    || output_composition_changed(
                        &previous_scene,
                        &previous_scene_rasters,
                        &state.scene,
                        &state.scene_rasters,
                        output,
                    )
                    || output_composition_changed(
                        &previous_background,
                        &previous_background_rasters,
                        &state.background,
                        &state.background_rasters,
                        output,
                    )
            });
        }
        drop(damage_span);
        if gpu_changed || color_changed {
            self.try_publish_source_color_management();
        }
        self.draw_damaged_outputs();
    }

    pub(in crate::compositor) fn sync_private_input(&self) {
        performance::recorder().set_private_input(
            self.wayland.desktop_appearance.lock_screen
                || self.wayland.desktop_appearance.credential_prompt
                || self.wayland.desktop_power.lock_required,
        );
    }

    pub(super) fn arm_generation_reload(
        &mut self,
        target: GenerationTarget,
        response: Option<ControlledReloadResponse>,
    ) {
        if response.as_ref().is_some_and(|response| {
            response.lifecycle.load(Ordering::Acquire) == CONTROL_RELOAD_CANCELLED
        }) {
            return;
        }
        let protected_canonical = self
            .reload_pending
            .as_ref()
            .map(|pending| &pending.target)
            .into_iter()
            .chain(
                self.reload_preparing
                    .as_ref()
                    .map(|preparing| &preparing.target),
            )
            .any(|existing| !reload_target_can_replace(existing, &target));
        if protected_canonical {
            if let Some(response) = response {
                let _ = cancel_pending_control_reload(&response.lifecycle);
                let _ = response.sender.send(GenerationControlResponse::rejected(
                    "a physical Super+W canonical reload is already armed",
                ));
            }
            info!(
                event = "desktop_reload_kept_canonical",
                requested = ?target,
                "candidate activation cannot replace an armed physical canonical reload"
            );
            return;
        }
        // Capture approvals belong to the generation being replaced. Both
        // accepted and rejected reload attempts release them; protocol objects
        // and application windows remain standing in the broker.
        self.wayland.stop_keyboard_delivery(true, true);
        if let Some(preparing) = self.application_registry_preparing.as_mut() {
            preparing.superseded = true;
            let response = match &mut preparing.request {
                PendingApplicationRegistryChange::DirectPreview { response, .. }
                | PendingApplicationRegistryChange::ExecutableReplacement { response, .. }
                | PendingApplicationRegistryChange::UserApplications { response, .. } => {
                    response.take()
                }
            };
            if let Some(response) = response {
                finish_controlled_reload(
                    response,
                    GenerationControlResponse::rejected(format!(
                        "the application-registry preparation was superseded by {target:?}"
                    )),
                );
            }
            info!(
                event = "application_snapshot_superseded",
                id = %preparing.id,
                target = ?target,
                "a desktop generation reload superseded app-registry preparation"
            );
        }
        if let Some(preparing) = self.reload_preparing.as_mut() {
            preparing.superseded = true;
            if let Some(response) = preparing.response.take() {
                finish_controlled_reload(
                    response,
                    GenerationControlResponse::rejected(format!(
                        "activation of {:?} was superseded by {target:?}",
                        preparing.target
                    )),
                );
            }
        }
        if let Some(superseded) = self.reload_pending.replace(PendingGenerationReload {
            target: target.clone(),
            response,
        }) {
            if let Some(response) = superseded.response {
                let _ = cancel_pending_control_reload(&response.lifecycle);
                let _ = response
                    .sender
                    .send(GenerationControlResponse::rejected(format!(
                        "activation of {:?} was superseded by {target:?}",
                        superseded.target
                    )));
            }
        }
        info!(
            event = "desktop_reload_armed",
            target = ?target,
            "reload will begin after every shortcut key is physically released"
        );
        self.maybe_reload_desktop();
    }

    pub(super) fn maybe_reload_desktop(&mut self) {
        if !self.running.load(Ordering::Acquire) {
            return;
        }
        if self.desktop_recovery.is_some() {
            return;
        }
        self.maybe_finish_application_registry_preparation();
        let shortcut_keys_released = self.pressed_keys.values().all(HashSet::is_empty);
        match self.reload_preparation_step(shortcut_keys_released) {
            ReloadPreparationStep::Wait => {}
            ReloadPreparationStep::Abandon => self.abandon_candidate_warmup(),
            // The candidate's warm-up and the commit each begin only once
            // nothing is waiting for the standing generation's answer, which
            // is waited for on the loop.
            ReloadPreparationStep::StartWarmup | ReloadPreparationStep::Finish
                if !self.registry_images_ready_for_change()
                    || !self.desktop_ready_for_handover() => {}
            ReloadPreparationStep::StartWarmup => self.start_candidate_warmup(),
            ReloadPreparationStep::Finish => self.finish_generation_reload_preparation(),
        }
        if self.reload_preparing.is_none() && shortcut_keys_released {
            if let Some(pending) = self.reload_pending.take() {
                self.start_generation_snapshot(pending);
            }
        }
    }

    /// Returns the next reload step: full reloads start and first-restore the candidate off-loop
    /// while the standing generation serves; only the final re-restore at commit blocks the loop.
    fn reload_preparation_step(&self, shortcut_keys_released: bool) -> ReloadPreparationStep {
        let Some(preparing) = self.reload_preparing.as_ref() else {
            return ReloadPreparationStep::Wait;
        };
        let abandoned = preparing.superseded
            || preparing.response.as_ref().is_some_and(|response| {
                response.lifecycle.load(Ordering::Acquire) == CONTROL_RELOAD_CANCELLED
            });
        match (&preparing.warmup, &preparing.snapshot) {
            (CandidateWarmup::Running, _) if abandoned => ReloadPreparationStep::Abandon,
            (CandidateWarmup::Running, _) => ReloadPreparationStep::Wait,
            (CandidateWarmup::Finished(_), _) if abandoned => ReloadPreparationStep::Finish,
            // The candidate renderer warms up beside the generation, off the
            // loop; the commit waits for it.
            (CandidateWarmup::Finished(_), _) if self.render_daemon_candidates_warming() => {
                ReloadPreparationStep::Wait
            }
            (CandidateWarmup::Finished(_), _) if shortcut_keys_released => {
                ReloadPreparationStep::Finish
            }
            (CandidateWarmup::NotStarted, Some(Err(_))) => ReloadPreparationStep::Finish,
            (CandidateWarmup::NotStarted, Some(Ok(_))) if abandoned => {
                ReloadPreparationStep::Finish
            }
            (CandidateWarmup::NotStarted, Some(Ok(snapshot))) if shortcut_keys_released => {
                if self.can_activate_repository_catalog_only(snapshot) {
                    ReloadPreparationStep::Finish
                } else {
                    ReloadPreparationStep::StartWarmup
                }
            }
            _ => ReloadPreparationStep::Wait,
        }
    }

    /// Starts and first-restores the candidate on a background thread within the preparation
    /// deadline, because initializing live session services can take seconds on slow hardware;
    /// nothing is published before commit.
    fn start_candidate_warmup(&mut self) {
        let Some(preparing) = self.reload_preparing.as_mut() else {
            return;
        };
        let Some(Ok(snapshot)) = preparing.snapshot.take() else {
            return;
        };
        let id = preparing.id;
        let deadline = preparing.deadline;
        preparing.warmup = CandidateWarmup::Running;
        self.update_desktop_environment();
        let renderer_executable = snapshot.renderer_executable.clone();
        let renderer_build_id = snapshot.renderer_build_id.clone();
        self.start_candidate_render_daemon_warmups(
            &renderer_executable,
            renderer_build_id.as_deref(),
        );
        let prepare = (|| -> Result<_> {
            let before = self.desktop_snapshot_for_restore()?;
            let namespace = self.broker_mount_namespace.try_clone()?;
            Ok((before, namespace))
        })();
        let (before, namespace) = match prepare {
            Ok(prepared) => prepared,
            Err(error) => {
                self.finish_candidate_warmup(id, Err(error));
                return;
            }
        };
        let group = self
            .login_session
            .as_ref()
            .map(|login| login.generation_cgroup_procs().to_path_buf());
        let session = self.application_session.clone();
        let active_directory = self.application_host.active_directory.clone();
        let listing = self.user_applications.listing.clone();
        let user_applications =
            listed_user_applications(&self.user_applications.entries, &listing).into_owned();
        let export_epoch = self.wayland.desktop.runtime_export_epoch();
        let sender = self.generation_snapshot_sender.clone();
        #[cfg(test)]
        let hold = self.candidate_warmup_hold.take();
        info!(
            event = "candidate_warmup_started",
            id = %id,
            candidate_id = %snapshot.candidate_id,
            windows = before.windows.len(),
            "starting and restoring the candidate while the standing generation keeps serving"
        );
        let started = thread::Builder::new()
            .name("seeddesk-generation-warmup".to_owned())
            .spawn(move || {
                let measured = crate::clock::measurement();
                let warmed = (move || -> Result<Box<WarmedCandidate>> {
                    let repository_catalog = read_repository_catalog(
                        &snapshot.applications,
                        BundledApplicationOrigin::ReusableSnapshot,
                        &active_directory,
                        &session,
                        Some(&deadline),
                    )?;
                    let mut worker = DesktopWorker::start_with_deadline(
                        &snapshot.desktop,
                        &session,
                        namespace.as_raw_fd(),
                        group.as_deref(),
                        Some(&deadline),
                    )?;
                    #[cfg(test)]
                    if let Some(hold) = hold {
                        let _ = hold.started.send(worker.process_id().unwrap_or_default());
                        let _ = hold.release.recv();
                    }
                    let (laid_catalog, _) = lay_user_applications(
                        &repository_catalog,
                        &user_applications,
                        &worker.manifest,
                        &listing,
                    );
                    let mut state = before;
                    state.repository_catalog_id = repository_catalog_identity(&laid_catalog);
                    worker.expect_runtime_export_epoch(export_epoch);
                    worker.restore_with_deadline(&state, &laid_catalog, Some(&deadline))?;
                    Ok(Box::new(WarmedCandidate {
                        snapshot,
                        repository_catalog,
                        worker,
                    }))
                })()
                .context("prepare the candidate generation");
                info!(
                    event = "candidate_warmup_finished",
                    id = %id,
                    succeeded = warmed.is_ok(),
                    warmup_ms = crate::clock::measured_since(measured).as_millis(),
                    "the candidate was started and restored off the loop"
                );
                if sender
                    .send(GenerationSnapshotFinished {
                        id,
                        outcome: GenerationPreparation::Warmup(warmed),
                    })
                    .is_err()
                {
                    warn!(
                        event = "candidate_warmup_result_lost",
                        "the compositor loop ended before the candidate's warm-up finished"
                    );
                }
            });
        if let Err(error) = started {
            self.finish_candidate_warmup(
                id,
                Err(error).context("start the candidate warm-up thread"),
            );
        }
    }

    fn finish_candidate_warmup(&mut self, id: Uuid, warmed: Result<Box<WarmedCandidate>>) {
        if let Some(preparing) = self
            .reload_preparing
            .as_mut()
            .filter(|preparing| preparing.id == id)
        {
            preparing.warmup = CandidateWarmup::Finished(warmed);
        }
    }

    /// Ends a superseded or cancelled reload whose candidate is still warming
    /// up. Its thread's answer finds no preparation and is dropped, which
    /// stops the candidate; the standing generation never stopped serving.
    fn abandon_candidate_warmup(&mut self) {
        self.abort_all_render_daemon_candidates();
        if let Some(preparing) = self.reload_preparing.take() {
            info!(
                event = "candidate_warmup_abandoned",
                id = %preparing.id,
                target = ?preparing.target,
                "a superseded or cancelled reload's candidate is dropped once its warm-up ends"
            );
        }
    }

    fn finish_generation_reload_preparation(&mut self) {
        let Some(PreparingGenerationReload {
            target,
            response,
            snapshot,
            superseded,
            warmup,
            ..
        }) = self.reload_preparing.take()
        else {
            return;
        };
        if superseded {
            self.abort_all_render_daemon_candidates();
            info!(
                event = "generation_snapshot_superseded",
                target = ?target,
                "discarded a prepared generation snapshot superseded before commit"
            );
            return;
        }
        if response.as_ref().is_some_and(|response| {
            response.lifecycle.load(Ordering::Acquire) == CONTROL_RELOAD_CANCELLED
        }) {
            self.abort_all_render_daemon_candidates();
            info!(
                event = "generation_snapshot_cancelled",
                target = ?target,
                "discarded a prepared generation snapshot after its pending request was cancelled"
            );
            return;
        }
        let prepared = match (warmup, snapshot) {
            (CandidateWarmup::Finished(warmed), _) => warmed.map(PreparedCandidate::Warm),
            (CandidateWarmup::NotStarted, Some(snapshot)) => {
                snapshot.map(|snapshot| PreparedCandidate::Cold(Box::new(snapshot)))
            }
            _ => Err(anyhow!(
                "the generation reload finished without a prepared candidate"
            )),
        };
        let result = match prepared {
            Ok(prepared) => {
                let can_start = response
                    .as_ref()
                    .is_none_or(|response| start_pending_control_reload(&response.lifecycle));
                if !can_start {
                    self.abort_all_render_daemon_candidates();
                    return;
                }
                self.reload_desktop_generation(target, prepared)
            }
            Err(error) => self.generation_reload_response(&target, Err(error)),
        };
        if let Some(response) = response {
            finish_controlled_reload(response, result);
        }
    }

    fn start_generation_snapshot(&mut self, pending: PendingGenerationReload) {
        // Beginning an actual attempt is a lifecycle boundary even when its
        // snapshot later proves invalid. Generation-owned service calls are
        // process-local and must not survive that failed attempt.
        self.close_active_desktop_service_requests();
        let catalog = match self.generation_catalog.try_clone() {
            Ok(catalog) => catalog,
            Err(error) => {
                let result = self.generation_reload_response(&pending.target, Err(error));
                if let Some(response) = pending.response {
                    finish_controlled_reload(response, result);
                }
                return;
            }
        };
        let id = Uuid::new_v4();
        let worker_id = id;
        let worker_target = pending.target.clone();
        let sender = self.generation_snapshot_sender.clone();
        let active_directory = self.application_host.active_directory.clone();
        let application_session = self.application_session.clone();
        let active_artifacts = self.active_artifacts();
        // The candidate's warm-up continues under the same bound once the
        // snapshot is ready, so the whole preparation leaves the commit room
        // in a controlled request's reply window.
        let deadline =
            OperationDeadline::after(MAX_GENERATION_SNAPSHOT_DURATION, "generation preparation");
        let worker = thread::Builder::new()
            .name("seeddesk-generation-snapshot".to_owned())
            .spawn(move || {
                let snapshot = {
                    let _span = performance::span(Phase::GenerationSnapshot);
                    // Measures each step in both `performance::span` and a per-activation journal
                    // line so slow previews can be diagnosed immediately without waiting for the
                    // minute snapshot or mixing activations.
                    let started = crate::clock::measurement();
                    let copied = {
                        let _span = performance::span(Phase::GenerationSnapshotCopy);
                        catalog.snapshot_with_deadline(&worker_target, Some(&deadline))
                    };
                    let copy_elapsed = crate::clock::measured_since(started);
                    copied.and_then(|mut snapshot| {
                        let started = crate::clock::measurement();
                        {
                            let _span = performance::span(Phase::GenerationSnapshotIdentity);
                            snapshot.renderer_build_id =
                                Some(probe_generation_snapshot_renderer_build_id(
                                    &snapshot,
                                    &application_session,
                                    &deadline,
                                )?);
                            snapshot.application_build_ids =
                                probe_generation_snapshot_application_build_ids(
                                    &snapshot,
                                    &active_directory,
                                    &application_session,
                                    &deadline,
                                )?;
                        }
                        let identity_elapsed = crate::clock::measured_since(started);
                        let started = crate::clock::measurement();
                        snapshot.active_comparison = Some({
                            let _span = performance::span(Phase::GenerationSnapshotCompare);
                            compare_candidate_with_active(
                                &snapshot,
                                active_artifacts,
                                Some(&deadline),
                            )?
                        });
                        let compare_elapsed = crate::clock::measured_since(started);
                        info!(
                            event = "generation_snapshot_prepared",
                            id = %worker_id,
                            applications = snapshot.application_build_ids.len(),
                            copy_ms = copy_elapsed.as_millis(),
                            identity_ms = identity_elapsed.as_millis(),
                            compare_ms = compare_elapsed.as_millis(),
                            "copied, identified and compared the candidate"
                        );
                        Ok(snapshot)
                    })
                };
                if sender
                    .send(GenerationSnapshotFinished {
                        id: worker_id,
                        outcome: GenerationPreparation::Snapshot(snapshot.map(Box::new)),
                    })
                    .is_err()
                {
                    warn!(
                        event = "generation_snapshot_result_lost",
                        "the compositor loop ended before snapshot preparation finished"
                    );
                }
            });
        match worker {
            Ok(_) => {
                info!(
                    event = "generation_snapshot_started",
                    id = %id,
                    target = ?pending.target,
                    "copying and verifying the candidate without blocking the compositor loop"
                );
                self.reload_preparing = Some(PreparingGenerationReload {
                    id,
                    target: pending.target,
                    response: pending.response,
                    snapshot: None,
                    superseded: false,
                    deadline,
                    warmup: CandidateWarmup::NotStarted,
                });
            }
            Err(error) => {
                let result = self.generation_reload_response(
                    &pending.target,
                    Err(error).context("start generation snapshot worker"),
                );
                if let Some(response) = pending.response {
                    finish_controlled_reload(response, result);
                }
            }
        }
    }

    pub(super) fn finish_generation_snapshot(&mut self, finished: GenerationSnapshotFinished) {
        let preparing = self
            .reload_preparing
            .as_mut()
            .filter(|preparing| preparing.id == finished.id);
        match (preparing, finished.outcome) {
            (Some(preparing), GenerationPreparation::Snapshot(snapshot))
                if preparing.snapshot.is_none()
                    && matches!(preparing.warmup, CandidateWarmup::NotStarted) =>
            {
                preparing.snapshot = Some(snapshot.map(|snapshot| *snapshot));
            }
            (Some(preparing), GenerationPreparation::Warmup(warmed))
                if matches!(preparing.warmup, CandidateWarmup::Running) =>
            {
                preparing.warmup = CandidateWarmup::Finished(warmed);
            }
            // A preparation abandoned while its thread ran gets its answer
            // here: a warmed candidate is dropped, which stops its process.
            (_, outcome) => {
                warn!(
                    event = "unexpected_generation_snapshot_result",
                    id = %finished.id,
                    expected_id = ?self.reload_preparing.as_ref().map(|preparing| preparing.id),
                    warmup = matches!(outcome, GenerationPreparation::Warmup(_)),
                    "discarding an unmatched, duplicate or abandoned preparation result"
                );
            }
        }
    }

    pub(super) fn confirm_active_generation(
        &self,
        candidate_id: &str,
        activation_token: &str,
    ) -> GenerationControlResponse {
        let unavailable = if self.desktop_recovery.is_some() {
            Some("The desktop is recovering. Wait until it responds before approving this version.")
        } else if self.wayland.desktop_error.is_some() {
            Some(
                "The desktop is not responding. Reload a working version before approving this version.",
            )
        } else {
            None
        };
        if let Some(reason) = unavailable {
            return GenerationControlResponse::rejected(reason);
        }
        confirm_active_identity(
            &self.active_generation,
            candidate_id,
            activation_token,
            self.reload_pending.is_some()
                || self.reload_preparing.is_some()
                || self
                    .application_registry_preparing
                    .as_ref()
                    .is_some_and(|preparing| !preparing.superseded),
        )
    }

    /// Checks whether an exact committed bundled replacement is still active; refuses while a
    /// reload is armed or preparing so callers cannot act on a registry about to be replaced.
    fn confirm_bundled_application_replacement(
        &self,
        request_id: &str,
        build_id: &str,
        applications: &[String],
        activation_token: &str,
    ) -> GenerationControlResponse {
        confirm_bundled_replacement_identity(
            self.active_bundled_replacement.as_ref(),
            request_id,
            build_id,
            applications,
            activation_token,
            self.reload_pending.is_some()
                || self.reload_preparing.is_some()
                || self
                    .application_registry_preparing
                    .as_ref()
                    .is_some_and(|preparing| !preparing.superseded),
        )
    }

    /// Polls whether a performance snapshot is due against the live cadence; the backing timer
    /// fires more often than the cadence so dynamic cadence changes take effect without re-arming.
    pub(super) fn maintain_performance_snapshot(&mut self) {
        if self.performance.snapshot_due() {
            self.request_performance_snapshot();
        }
    }

    /// Starts a high-rate performance capture window anchored to now and requests an immediate
    /// sample to close the prior interval; if the worker is busy, the request queues without
    /// extending expiry.
    pub(super) fn begin_performance_capture(
        &mut self,
        window: crate::performance::CaptureWindow,
    ) -> Result<()> {
        self.performance.begin_capture_window(window)?;
        info!(
            event = "performance_capture_window_started",
            interval_seconds = window.interval.as_secs(),
            window_seconds = window.duration.as_secs()
        );
        self.maintain_performance_snapshot();
        Ok(())
    }

    /// Dispatches broker snapshot context off-thread without blocking; write failures are logged
    /// and ignored to keep the session alive (unwritable directories already fail startup).
    pub(super) fn request_performance_snapshot(&mut self) {
        let context = {
            let _span = performance::span(Phase::PerformanceContext);
            self.performance_context()
        };
        self.performance.request(context);
    }

    /// Builds broker-only `SnapshotContext` (session, processes, declared generation app IDs)
    /// without naming any window, client, or document.
    fn performance_context(&self) -> performance::SnapshotContext {
        let windows = self.wayland.window_snapshots();
        performance::SnapshotContext {
            run_id: self.run_id.clone(),
            broker_build_id: crate::build_id().to_owned(),
            generation_build_id: self.active_generation.build_id.clone(),
            generation_candidate_id: self.active_generation.candidate_id.clone(),
            membership: performance::SessionMembership {
                broker_pid: process_id_of(std::process::id()),
                generation_pid: process_id_of(self.wayland.desktop.pid()),
                applications: self
                    .application_children
                    .iter()
                    .map(|child| {
                        (
                            child.application_id.clone(),
                            process_id_of(child.child.id()),
                        )
                    })
                    .collect(),
                application_process_roles: self
                    .wayland
                    .application_process_roles
                    .iter()
                    .filter(|(instance, registered)| {
                        self.application_children.iter().any(|child| {
                            child.instance == **instance
                                && child.application_id == registered.application_id
                                && child.child.id() == registered.launch_pid
                        })
                    })
                    .map(
                        |(_, registered)| performance::ApplicationProcessRoleMembership {
                            application_id: registered.application_id.clone(),
                            roots: registered.roots.clone(),
                        },
                    )
                    .collect(),
            },
            desktop: performance::DesktopReport {
                outputs: self.surface_count(),
                windows: self.wayland.windows.len(),
                windows_drawn: windows.len(),
                popups: windows.iter().map(|window| window.popups.len()).sum(),
                applications_running: self.application_children.len(),
                session_active: self.session.is_active(),
                generation_failed: self.wayland.desktop_error.is_some(),
            },
            graphics: self.graphics_report(),
            appearance: Some(self.appearance_report()),
        }
    }

    /// What the desktop draws with: the theme the generation last reported,
    /// and which GPU effects the active scene declares. A theme from an asset
    /// repository is stated as one and nothing more.
    fn appearance_report(&self) -> performance::AppearanceReport {
        let scene = &self.wayland.desktop_appearance.gpu_scene;
        performance::AppearanceReport::of(
            performance::recorder().theme().as_ref(),
            scene.effect.is_some(),
            0,
            scene.background_program.is_some(),
        )
    }

    /// Reports per-device drivers, renderer capabilities, and display budgets/buffers purely as
    /// hardware/mode metadata independent of open user content.
    fn graphics_report(&self) -> performance::GraphicsReport {
        let mut reported = self
            .devices
            .iter()
            .map(|(node, device)| (device.performance_report(), node.dev_id(), device))
            .collect::<Vec<_>>();
        reported.sort_by(|(left, left_id, _), (right, right_id, _)| {
            (&left.driver, left_id).cmp(&(&right.driver, right_id))
        });
        let mut displays = reported
            .iter()
            .enumerate()
            .flat_map(|(index, (_, _, device))| {
                device
                    .surfaces
                    .values()
                    .map(move |surface| (index, surface))
            })
            .map(|(device, surface)| {
                let grid = surface.grid();
                let refresh_mhz = refresh_millihertz(surface.mode);
                performance::DisplayReport {
                    output: performance::normalized_key(&surface.output.name()),
                    width: grid.device_width,
                    height: grid.device_height,
                    refresh_mhz,
                    refresh_period_ms: refresh_period(surface.mode).as_secs_f64() * 1000.0,
                    scale_percent: surface.scale_percent,
                    scanout_pixels: u64::try_from(device_area(
                        grid.device_width,
                        grid.device_height,
                    ))
                    .unwrap_or(0),
                    format: surface
                        .scanout
                        .map(|scanout| performance::format_code(scanout.code))
                        .unwrap_or_default(),
                    modifier: surface
                        .scanout
                        .map(|scanout| performance::modifier_name(scanout.modifier))
                        .unwrap_or_default(),
                    overlay_planes: surface.overlay_planes,
                    cursor_planes: surface.cursor_planes,
                    device: Some(device),
                }
            })
            .collect::<Vec<_>>();
        displays.sort_by(|left, right| left.output.cmp(&right.output));
        let devices = reported.into_iter().map(|(report, _, _)| report).collect();
        performance::GraphicsReport { devices, displays }
    }

    /// Polled every second because the event loop only receives DRM hotplug events, not HID.
    pub(super) fn refresh_session_hid_access(&mut self) {
        let allowed = self.effective_session_hid_devices(&[]);
        self.hid_access.refresh(&allowed);
        self.replace_background_halves_with_changed_hid_devices();
    }

    pub(super) fn dispatch_wall_clock_tick(&mut self, now: SystemTime) {
        let _span = performance::span(Phase::WallClockTick);
        if self.input_suspended
            || !self.desktop_restored
            || !self.wayland.desktop.manifest.input_interest.wall_clock
        {
            return;
        }
        if let Some(time) = wall_clock_time_at(now) {
            self.dispatch_desktop_event(DesktopEvent::Clock { time });
        }
    }

    /// Drains and resets frame-stat counters unconditionally every wall-second tick so
    /// paused/uninterested stretches never inflate later rates. Measures the divisor on the
    /// monotonic clock because wall-clock ticks chase NTP slews/steps and loop lag.
    pub(super) fn dispatch_frame_statistics_tick(&mut self) {
        let sampled = crate::clock::measurement();
        let interval = sampled.saturating_duration_since(self.frame_sample);
        self.frame_sample = sampled;
        let presented = self.model.take_presented_frames();
        if self.input_suspended
            || !self.desktop_restored
            || !self
                .wayland
                .desktop
                .manifest
                .input_interest
                .frame_statistics
        {
            return;
        }
        // Surfaces are counted by the same sorted key order that assigns
        // `model_index` and builds the display inventory, so a count and the
        // display it belongs to meet at one index.
        let displays = self
            .sorted_surface_keys()
            .into_iter()
            .filter_map(|key| self.surface(key))
            .map(|surface| surface.output.name())
            .zip(presented)
            .map(|(display, presented)| DisplayFrameCount { display, presented })
            .collect();
        self.dispatch_desktop_event(DesktopEvent::Frames {
            interval_micros: u64::try_from(interval.as_micros()).unwrap_or(u64::MAX),
            displays,
        });
    }
}

pub(super) fn candidate_requires_renderer_reload(
    active_renderer_executable: &Path,
    active_daemon_build_id: Option<&str>,
    candidate_renderer_executable: &Path,
    candidate_renderer_build_id: Option<&str>,
) -> bool {
    if candidate_renderer_executable.as_os_str().is_empty() {
        return false;
    }
    if candidate_renderer_executable != active_renderer_executable {
        return true;
    }
    match (active_daemon_build_id, candidate_renderer_build_id) {
        (Some(active_id), Some(candidate_id)) => active_id != candidate_id,
        _ => false,
    }
}

/// What the person is told when an asset repository app's background half
/// stays held because its rebuild for the running SeedDesk failed. The title
/// may be long, so it belongs in the body rather than the bounded summary.
fn user_application_rebuild_failed_notice(title: &str) -> DesktopEvent {
    DesktopEvent::OperationalNotice {
        summary: "An app's background work did not start".to_owned(),
        body: format!(
            "“{title}” was made for an earlier version of SeedDesk, and SeedDesk could not rebuild it for this one, so the part of it that runs in the background was not started. Its window may still open. The Asset Repositories page in Settings shows why the rebuild failed; once a rebuild succeeds, SeedDesk starts it."
        ),
    }
}
