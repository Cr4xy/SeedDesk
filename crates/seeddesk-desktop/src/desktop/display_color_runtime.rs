//! Input-loop adapter: bounded worker publication and memoized declarations.
use super::*;
use seeddesk_core::color::CompiledDisplayProfile;
use seeddesk_core::desktop_protocol::{
    OutputColorDeclaration, OutputColorPipelineIdentity, PhysicalOutputTarget,
    MAX_OUTPUT_COLOR_DECLARATIONS,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum TemporaryColorChoice {
    Follow,
    On,
    Off,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct ColorTrial {
    pub(super) previous_id: u64,
    pub(super) id: Option<u64>,
    pub(super) session: Vec<SessionProfileBinding>,
    pub(super) retained: BTreeSet<String>,
    pub(super) temporary: Option<NightLightOverride>,
}

/// Display colors to try: what Apply in the panel and every change made in Settings hand over.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct ColorProposal {
    pub(super) preferences: DisplayColorPreferences,
    /// Profiles of monitors without an identity, which last for this session.
    pub(super) session: Vec<SessionProfileBinding>,
    /// None leaves a temporary choice standing.
    pub(super) temporary: Option<TemporaryColorChoice>,
}

impl ColorProposal {
    /// The colors in use, which a change made in Settings starts from. What is staged in the
    /// panel stays there.
    pub(super) fn in_use(state: &DesktopState) -> Self {
        Self {
            preferences: persistent_state(state).display_color.clone(),
            session: generation_state(state)
                .display_color
                .session_profiles
                .clone(),
            temporary: None,
        }
    }

    /// What the panel has staged.
    fn staged(state: &DesktopState) -> Self {
        let color = &generation_state(state).display_color;
        Self {
            preferences: color_preferences_for_ui(state),
            session: color
                .draft_session_profiles
                .clone()
                .unwrap_or_else(|| color.session_profiles.clone()),
            temporary: color.draft_override,
        }
    }

    pub(super) fn references(&self) -> impl Iterator<Item = String> + '_ {
        self.preferences
            .profiles
            .iter()
            .map(|binding| &binding.profile)
            .chain(self.session.iter().map(|binding| &binding.profile))
            .cloned()
    }

    pub(super) fn profile_for(&self, target: &PhysicalOutputTarget) -> Option<&str> {
        self.preferences.profile_for(target).or_else(|| {
            self.session
                .iter()
                .find(|binding| binding.target == *target)
                .map(|binding| binding.profile.as_str())
        })
    }

    pub(super) fn remove(&mut self, target: &PhysicalOutputTarget) {
        self.preferences.profiles.retain(|binding| {
            !(binding.connector == target.name
                && target.monitor_fingerprint.as_ref() == Some(&binding.monitor_fingerprint))
        });
        self.session.retain(|binding| binding.target != *target);
    }

    fn assign(&mut self, target: PhysicalOutputTarget, profile: String) {
        self.remove(&target);
        if let Some(monitor_fingerprint) = target.monitor_fingerprint {
            self.preferences.profiles.push(MonitorProfileBinding {
                connector: target.name,
                monitor_fingerprint,
                profile,
            });
        } else {
            self.session.push(SessionProfileBinding { target, profile });
        }
    }
}

#[derive(Clone, PartialEq)]
struct ColorKey {
    preferences: DisplayColorPreferences,
    session: Vec<SessionProfileBinding>,
    targets: Vec<Option<PhysicalOutputTarget>>,
    active: bool,
    profile_revision: u64,
}
struct CachedColorIdentity {
    declaration: OutputColorDeclaration,
    identity: OutputColorPipelineIdentity,
}

#[derive(Default)]
struct ColorRuntime {
    profiles: BTreeMap<String, CompiledDisplayProfile>,
    loaded: BTreeSet<String>,
    job: Option<ProfileJob>,
    wanted: Option<(u64, ProfileWork)>,
    profile_revision: u64,
    key: Option<ColorKey>,
    declarations: Vec<OutputColorDeclaration>,
    identities: Vec<CachedColorIdentity>,
    #[cfg(test)]
    identity_hashes: u64,
}
thread_local! {
    static DISPLAY_COLORS: RefCell<ColorRuntime> = RefCell::new(ColorRuntime::default());
}

pub(super) fn profile_store_path(home: &Path, data_home: Option<&OsStr>) -> PathBuf {
    let data = data_home
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"));
    data.join("seeddesk/display-profiles")
}

fn color_store_root() -> Option<PathBuf> {
    // Session home is broker-declared. XDG's override is valid only when
    // absolute; the standard data home is its fallback, never host HOME.
    let home = session_home()?;
    Some(profile_store_path(
        home,
        std::env::var_os("XDG_DATA_HOME").as_deref(),
    ))
}

pub(super) fn color_controls_ready(state: &DesktopState) -> bool {
    !generation_state(state).locked()
        && !matches!(
            state.display_change,
            DisplayChange::Pending { .. } | DisplayChange::Saving { .. }
        )
        && generation_state(state).display_color.trial.is_none()
}

pub(super) fn color_references(state: &DesktopState) -> BTreeSet<String> {
    let color = &generation_state(state).display_color;
    persistent_state(state)
        .display_color
        .profiles
        .iter()
        .map(|binding| binding.profile.clone())
        .chain(
            color
                .session_profiles
                .iter()
                .map(|binding| binding.profile.clone()),
        )
        .chain(
            color
                .draft
                .iter()
                .flat_map(|draft| draft.profiles.iter().map(|binding| binding.profile.clone())),
        )
        .chain(
            color
                .draft_session_profiles
                .iter()
                .flatten()
                .map(|binding| binding.profile.clone()),
        )
        .chain(
            color
                .trial
                .iter()
                .flat_map(|trial| trial.retained.iter().cloned()),
        )
        .chain(color.imported.iter().flat_map(ColorProposal::references))
        .collect()
}

fn queue_profile_work(state: &mut DesktopState, token: u64, work: ProfileWork) {
    DISPLAY_COLORS.with(|held| {
        let mut held = held.borrow_mut();
        if let Some(job) = &held.job {
            job.cancel();
        }
        held.wanted = Some((token, work));
    });
    request_wake(state, 50_000);
}

pub(super) fn cancel_color_import(state: &mut DesktopState) -> DesktopAction {
    update_generation_state(state, |generation| {
        let color = &mut generation.display_color;
        color.import_token = color.import_token.wrapping_add(1);
        color.import_busy = false;
        color.import_target = None;
        color.import_for_settings = false;
        color.imported = None;
    });
    DISPLAY_COLORS.with(|held| {
        let mut held = held.borrow_mut();
        if let Some(job) = &held.job {
            job.cancel();
        }
        held.wanted = None;
    });
    let mut generation = owned_generation_state(state);
    let chooser = if generation
        .portal_file_chooser
        .as_ref()
        .is_some_and(|chooser| chooser.asker == FileQuestionAsker::DisplayColor)
    {
        generation.portal_file_chooser.take()
    } else {
        None
    };
    let Some(chooser) = chooser else {
        return DesktopAction::None;
    };
    let closes = close_the_question_window(state, &mut generation, chooser.window);
    write_generation_state(state, generation);
    desktop_actions(
        closes
            .into_iter()
            .chain([retire_file_question(chooser, portal::Refusal::Cancelled)]),
    )
}

pub(super) fn start_color_profile_import(
    state: &mut DesktopState,
    generation: &mut GenerationState,
    paths: &[Vec<u8>],
) {
    let Some(path) = paths
        .first()
        .filter(|_| paths.len() == 1)
        .and_then(|path| path_from_bytes(path))
    else {
        generation.display_color.notice =
            Some(ui_static("Choose one regular ICC file.").to_owned());
        return;
    };
    let target = generation.display_color.import_target.as_ref();
    if !color_controls_ready(state)
        || target.is_none_or(|target| {
            !state
                .displays
                .iter()
                .any(|display| display.physical_target().as_ref() == Some(target))
        })
    {
        generation.display_color.notice = Some(
            ui_static("The selected monitor changed. Choose it again before importing.").to_owned(),
        );
        generation.display_color.import_target = None;
        return;
    }
    if color_references(state).len() > MAX_DISPLAY_PROFILES {
        generation.display_color.notice = Some(
            ui_static("Remove an unused profile assignment before importing another.").to_owned(),
        );
        return;
    }
    generation.display_color.import_busy = true;
    generation.display_color.notice = None;
    let token = generation.display_color.import_token;
    queue_profile_work(
        state,
        token,
        ProfileWork::Import {
            path,
            retained: color_references(state),
        },
    );
}

pub(super) fn accept_color_profile_completion(
    state: &mut DesktopState,
    token: u64,
    completion: ProfileCompletion,
) {
    match completion {
        ProfileCompletion::Failed(reason) => {
            if token != 0
                && (generation_state(state).display_color.import_token != token
                    || !generation_state(state).display_color.import_busy)
            {
                return;
            }
            if token == 0 {
                let references = color_references(state);
                DISPLAY_COLORS.with(|held| held.borrow_mut().loaded.extend(references));
            }
            update_generation_state(state, |generation| {
                generation.display_color.import_busy = false;
                generation.display_color.notice = Some(reason);
            });
        }
        ProfileCompletion::Loaded(results) => {
            let wanted = color_references(state);
            let mut error = None;
            DISPLAY_COLORS.with(|held| {
                let mut held = held.borrow_mut();
                for (reference, result) in results {
                    if !wanted.contains(&reference) {
                        continue;
                    }
                    held.loaded.insert(reference.clone());
                    match result {
                        Ok(profile) => {
                            held.profiles.insert(reference, profile);
                        }
                        Err(reason) => error = Some(reason),
                    }
                }
                held.profile_revision = held.profile_revision.wrapping_add(1);
            });
            if let Some(error) = error {
                update_generation_state(state, |generation| {
                    generation.display_color.notice = Some(error)
                });
            }
        }
        ProfileCompletion::Imported(result) => {
            let color = generation_state(state).display_color.clone();
            if color.import_token != token || !color.import_busy {
                return;
            }
            let target = color.import_target.filter(|target| {
                state
                    .displays
                    .iter()
                    .any(|display| display.physical_target().as_ref() == Some(target))
            });
            if !color_controls_ready(state) || target.is_none() {
                cancel_color_import(state);
                update_generation_state(state, |generation| {
                    generation.display_color.notice = Some(
                        ui_static(
                            "The monitor or display trial changed. Import the profile again.",
                        )
                        .to_owned(),
                    )
                });
                return;
            }
            let target = target.expect("current target");
            match result {
                Err(reason) => update_generation_state(state, |generation| {
                    generation.display_color.import_busy = false;
                    generation.display_color.notice = Some(reason);
                }),
                Ok(profile) => {
                    let profile = *profile;
                    let reference = profile.fingerprint().to_owned();
                    let mut references = color_references(state);
                    references.insert(reference.clone());
                    if references.len() > MAX_DISPLAY_PROFILES {
                        update_generation_state(state, |generation| {
                            generation.display_color.import_busy = false;
                            generation.display_color.notice = Some(
                                ui_static(
                                    "Remove an unused profile assignment before importing another.",
                                )
                                .to_owned(),
                            );
                        });
                        return;
                    }
                    let mut proposal = if color.import_for_settings {
                        ColorProposal::in_use(state)
                    } else {
                        ColorProposal::staged(state)
                    };
                    proposal.assign(target, reference.clone());
                    if proposal.preferences.profiles.len() > MAX_DISPLAY_PROFILES
                        || proposal.session.len() > MAX_DISPLAY_PROFILES
                    {
                        update_generation_state(state, |generation| {
                            generation.display_color.import_busy = false;
                            generation.display_color.notice = Some(ui_static("Up to eight monitor assignments can be kept. Forget an absent assignment, Apply and Keep, then import again.").to_owned());
                        });
                        return;
                    }
                    DISPLAY_COLORS.with(|held| {
                        let mut held = held.borrow_mut();
                        held.profiles
                            .retain(|reference, _| references.contains(reference));
                        held.loaded.insert(reference.clone());
                        held.profiles.insert(reference.clone(), profile);
                        held.profile_revision = held.profile_revision.wrapping_add(1);
                    });
                    update_generation_state(state, |generation| {
                        let color = &mut generation.display_color;
                        color.import_busy = false;
                        color.import_target = None;
                        if std::mem::take(&mut color.import_for_settings) {
                            color.imported = Some(proposal);
                            return;
                        }
                        color.draft = Some(proposal.preferences);
                        color.draft_session_profiles = Some(proposal.session);
                        color.notice = Some(
                            ui_static("Profile ready. Apply it, then Keep to save the choice.")
                                .to_owned(),
                        );
                    });
                    // What Settings asked for is tried on the next wake.
                    request_wake(state, MIN_DESKTOP_WAKE_MICROS);
                }
            }
        }
    }
}

pub(super) fn remove_color_profile(state: &mut DesktopState, target: &PhysicalOutputTarget) {
    let mut staged = ColorProposal::staged(state);
    staged.remove(target);
    update_generation_state(state, |generation| {
        let color = &mut generation.display_color;
        color.draft = Some(staged.preferences);
        color.draft_session_profiles = Some(staged.session);
        color.notice = None;
    });
}

/// Reads the profile in `path` for a monitor on the worker, and then tries it. The panel's own
/// import instead waits there for Apply.
pub(super) fn import_color_profile_for_settings(
    state: &mut DesktopState,
    target: PhysicalOutputTarget,
    path: &[u8],
) -> Result<(), String> {
    let color = &generation_state(state).display_color;
    if color.import_busy || color.imported.is_some() {
        return Err(ui_text(
            "Another color profile is still being read. Try again in a moment.",
        ));
    }
    if !color_controls_ready(state) || color_profile_question_open(state) {
        return Err(ui_text(
            "Finish the open file question or display trial before importing.",
        ));
    }
    cancel_color_import(state);
    let mut generation = owned_generation_state(state);
    generation.display_color.import_target = Some(target);
    generation.display_color.import_for_settings = true;
    start_color_profile_import(state, &mut generation, &[path.to_vec()]);
    let refusal = (!generation.display_color.import_busy).then(|| {
        generation.display_color.import_target = None;
        generation.display_color.import_for_settings = false;
        generation.display_color.notice.take().unwrap_or_default()
    });
    write_generation_state(state, generation);
    refusal.map_or(Ok(()), Err)
}

/// Tries the profile Settings imported, once it was read.
pub(super) fn try_imported_color_profile(state: &mut DesktopState) -> DesktopAction {
    if generation_state(state).display_color.imported.is_none() {
        return DesktopAction::None;
    }
    let mut imported = None;
    update_generation_state(state, |generation| {
        imported = generation.display_color.imported.take();
    });
    let outcome = if blocked(state) {
        Err(ui_text("The desktop is locked or waiting for an answer."))
    } else if !color_controls_ready(state) {
        Err(ui_text(
            "The monitor or display trial changed. Import the profile again.",
        ))
    } else {
        propose_color(state, imported.expect("read a moment ago"))
    };
    outcome.unwrap_or_else(|reason| {
        update_generation_state(state, |generation| {
            generation.display_color.notice = Some(reason);
        });
        DesktopAction::None
    })
}

/// Whether the panel's own question which profile to import still stands.
pub(super) fn color_profile_question_open(state: &DesktopState) -> bool {
    generation_state(state)
        .portal_file_chooser
        .as_ref()
        .is_some_and(|chooser| chooser.asker == FileQuestionAsker::DisplayColor)
}

pub(super) fn settle_color_policy(state: &mut DesktopState) {
    settle_color_trial(state);
    let color = generation_state(state).display_color.clone();
    let expired = color.temporary.as_ref().is_some_and(|temporary| {
        generation_state(state)
            .clock
            .is_some_and(|time| !temporary.valid_at(time))
    });
    let fresh_session: Vec<_> = color
        .session_profiles
        .iter()
        .filter(|binding| {
            state
                .displays
                .iter()
                .any(|display| display.physical_target().as_ref() == Some(&binding.target))
        })
        .cloned()
        .collect();
    let fresh_draft_session = color.draft_session_profiles.as_ref().map(|bindings| {
        bindings
            .iter()
            .filter(|binding| {
                state
                    .displays
                    .iter()
                    .any(|display| display.physical_target().as_ref() == Some(&binding.target))
            })
            .cloned()
            .collect::<Vec<_>>()
    });
    if expired
        || fresh_session != color.session_profiles
        || fresh_draft_session != color.draft_session_profiles
    {
        update_generation_state(state, |generation| {
            if expired {
                generation.display_color.temporary = None;
            }
            generation.display_color.session_profiles = fresh_session;
            generation.display_color.draft_session_profiles = fresh_draft_session;
        });
    }
    let references = color_references(state);
    let missing = DISPLAY_COLORS.with(|held| {
        references
            .difference(&held.borrow().loaded)
            .cloned()
            .collect::<BTreeSet<_>>()
    });
    if !missing.is_empty()
        && DISPLAY_COLORS.with(|held| {
            let held = held.borrow();
            held.job.is_none() && held.wanted.is_none()
        })
        && color_store_root().is_some()
        && !cfg!(test)
    {
        queue_profile_work(
            state,
            0,
            ProfileWork::Load {
                references: missing,
            },
        );
    }
    let completed = DISPLAY_COLORS.with(|held| {
        let mut held = held.borrow_mut();
        let job = held.job.as_mut()?;
        if !job.finished() {
            return None;
        }
        let token = job.token;
        let result = job.take();
        held.job = None;
        result.map(|result| (token, result))
    });
    if let Some((token, completion)) = completed {
        accept_color_profile_completion(state, token, completion);
    }
    let wanted = DISPLAY_COLORS.with(|held| {
        let mut held = held.borrow_mut();
        if held.job.is_none() {
            held.wanted.take()
        } else {
            None
        }
    });
    if let Some((token, work)) = wanted {
        let started = color_store_root()
            .ok_or_else(|| {
                ui_static("The desktop has not finished starting. Try again shortly.").to_owned()
            })
            .and_then(|root| ProfileJob::start(token, root, work));
        match started {
            Ok(job) => DISPLAY_COLORS.with(|held| held.borrow_mut().job = Some(job)),
            Err(reason) => update_generation_state(state, |generation| {
                generation.display_color.import_busy = false;
                generation.display_color.notice = Some(reason);
            }),
        }
    }
    if DISPLAY_COLORS.with(|held| {
        let held = held.borrow();
        held.job.is_some() || held.wanted.is_some()
    }) {
        request_wake(state, 50_000);
    }
    if matches!(
        state.display_change,
        DisplayChange::Pending { .. } | DisplayChange::Saving { .. }
    ) || generation_state(state).display_color.trial.is_some()
    {
        return;
    }
    let references = color_references(state);
    DISPLAY_COLORS.with(|held| {
        let mut held = held.borrow_mut();
        held.profiles
            .retain(|reference, _| references.contains(reference));
        held.loaded
            .retain(|reference| references.contains(reference));
    });
    let preferences = persistent_state(state).display_color.clone();
    let color = generation_state(state).display_color.clone();
    let active = preferences.effective(generation_state(state).clock, color.temporary.as_ref());
    DISPLAY_COLORS.with(|held| {
        let mut held = held.borrow_mut();
        let key = ColorKey {
            preferences: preferences.clone(),
            session: color.session_profiles.clone(),
            targets: state
                .displays
                .iter()
                .map(DesktopDisplay::physical_target)
                .collect(),
            active,
            profile_revision: held.profile_revision,
        };
        if held.key.as_ref() == Some(&key) {
            return;
        }
        // Until reload's off-thread asset read completes, preserve the last
        // accepted declaration only on its exact still-current target.
        let accepted = preferences
            .profiles
            .iter()
            .map(|binding| &binding.profile)
            .chain(
                color
                    .session_profiles
                    .iter()
                    .map(|binding| &binding.profile),
            );
        if accepted
            .into_iter()
            .any(|reference| !held.loaded.contains(reference))
        {
            held.declarations = state
                .appearance
                .output_colors
                .iter()
                .filter(|declaration| {
                    state.displays.iter().any(|display| {
                        display.physical_target().as_ref() == Some(&declaration.target)
                    })
                })
                .cloned()
                .collect();
            return;
        }
        match color_declarations(
            &preferences,
            &color.session_profiles,
            &state.displays,
            active,
            &held.profiles,
        ) {
            Ok(declarations) => {
                held.declarations = declarations;
                held.key = Some(key);
            }
            Err(error) => {
                held.declarations = state
                    .appearance
                    .output_colors
                    .iter()
                    .filter(|declaration| {
                        state.displays.iter().any(|display| {
                            display.physical_target().as_ref() == Some(&declaration.target)
                        })
                    })
                    .cloned()
                    .collect();
                held.key = Some(key);
                update_generation_state(state, |generation| {
                    generation.display_color.notice = Some(error.to_string())
                });
            }
        }
    });
}

pub(super) fn color_profile_revision() -> u64 {
    DISPLAY_COLORS.with(|colors| colors.borrow().profile_revision)
}

pub(super) fn color_output_declarations(state: &DesktopState) -> Vec<OutputColorDeclaration> {
    if matches!(
        state.display_change,
        DisplayChange::Pending { .. } | DisplayChange::Saving { .. }
    ) || generation_state(state).display_color.trial.is_some()
    {
        return state.appearance.output_colors.clone();
    }
    DISPLAY_COLORS.with(|held| held.borrow().declarations.clone())
}

pub(super) fn color_profile_label(reference: &str) -> String {
    DISPLAY_COLORS.with(|held| {
        held.borrow()
            .profiles
            .get(reference)
            .map(|profile| bounded_profile_description(profile.description()))
            .filter(|description| !description.is_empty())
            .unwrap_or_else(|| ui_static("Saved profile; not loaded").to_owned())
    })
}

#[cfg(test)]
pub(super) fn reset_color_runtime() {
    DISPLAY_COLORS.with(|held| *held.borrow_mut() = ColorRuntime::default());
}

fn display_change_id(change: &DisplayChange) -> u64 {
    match change {
        DisplayChange::Idle => 0,
        DisplayChange::Pending { id, .. }
        | DisplayChange::Saving { id }
        | DisplayChange::Finished { id, .. } => *id,
    }
}

pub(super) fn apply_color_settings(state: &mut DesktopState) -> DesktopAction {
    if !color_controls_ready(state)
        || generation_state(state).display_color.import_busy
        || color_profile_question_open(state)
    {
        return DesktopAction::None;
    }
    let staged = ColorProposal::staged(state);
    propose_color(state, staged).unwrap_or_else(|reason| {
        update_generation_state(state, |generation| {
            generation.display_color.notice = Some(reason);
        });
        DesktopAction::None
    })
}

/// Hands display colors to the broker, which tries them until the person keeps them, or says why
/// they cannot be tried. The panel makes way for the question.
pub(super) fn propose_color(
    state: &mut DesktopState,
    proposal: ColorProposal,
) -> Result<DesktopAction, String> {
    let mut retained = color_references(state);
    retained.extend(proposal.references());
    let ColorProposal {
        preferences: prefs,
        session,
        temporary,
    } = proposal;
    prefs
        .validate()
        .map_err(|error| ui_text(&error.to_string()))?;
    let time = generation_state(state).clock;
    let temporary = match temporary {
        Some(TemporaryColorChoice::Follow) => None,
        Some(choice) => {
            let time = time.ok_or_else(|| {
                ui_text("The local clock is not available yet. Try again shortly.")
            })?;
            Some(NightLightOverride::until_boundary(
                &prefs,
                time,
                choice == TemporaryColorChoice::On,
            ))
        }
        None => generation_state(state).display_color.temporary.clone(),
    };
    let active = prefs.effective(time, temporary.as_ref());
    let declarations = DISPLAY_COLORS
        .with(|held| {
            color_declarations(
                &prefs,
                &session,
                &state.displays,
                active,
                &held.borrow().profiles,
            )
        })
        .map_err(|error| ui_text(&error.to_string()))?;
    if state.displays.is_empty()
        || state
            .displays
            .iter()
            .any(|display| display.physical_target().is_none())
    {
        return Err(ui_text(
            "Physical monitor information is unavailable. Reconnect the display and try again.",
        ));
    }
    let displays = state
        .displays
        .iter()
        .zip(&state.outputs)
        .map(|(display, rectangle)| DisplayConfiguration {
            enabled: true,
            name: display.name.clone(),
            x: rectangle.x,
            y: rectangle.y,
            mode: display.mode,
            scale_percent: display.scale_percent,
            primary: display.primary,
            orientation: display.orientation,
            mirror_of: display.mirror_of.clone(),
            adaptive_sync: display.adaptive_sync,
        })
        .chain(
            state
                .disabled_displays
                .iter()
                .map(|display| DisplayConfiguration {
                    enabled: false,
                    name: display.name.clone(),
                    x: 0,
                    y: 0,
                    mode: display.mode,
                    scale_percent: display.scale_percent,
                    orientation: display.orientation,
                    primary: false,
                    mirror_of: None,
                    adaptive_sync: display.adaptive_sync,
                }),
        )
        .collect();
    let mut proposed = owned_persistent_state(state);
    proposed.display_color = prefs;
    if let Err(error) = validate_saved_settings(&proposed) {
        eprintln!("display_settings_not_proposed reason={error:#}");
        return Err(ui_text("These colors could not be used."));
    }
    let proposed = encode_private(&proposed);
    if serde_json::to_vec(&proposed).map_or(true, |bytes| bytes.len() > 64 * 1024) {
        return Err(ui_text("Saved desktop settings have no room for this profile assignment. Remove an unused assignment first."));
    }
    let previous_id = display_change_id(&state.display_change);
    update_generation_state(state, |generation| {
        generation.display_color.trial = Some(ColorTrial {
            previous_id,
            id: None,
            session,
            temporary,
            retained,
        });
        generation.settings = None;
    });
    Ok(DesktopAction::ConfigureDisplays {
        displays,
        output_colors: Some(declarations),
        timeout_seconds: DISPLAY_CONFIRMATION_SECONDS,
        persistent_state: proposed,
    })
}

pub(super) fn settle_color_trial(state: &mut DesktopState) {
    let Some(mut trial) = generation_state(state).display_color.trial.clone() else {
        return;
    };
    match state.display_change {
        DisplayChange::Pending { id, .. } | DisplayChange::Saving { id }
            if id != trial.previous_id =>
        {
            if trial.id != Some(id) {
                trial.id = Some(id);
                update_generation_state(state, |generation| {
                    generation.display_color.trial = Some(trial)
                });
            }
        }
        DisplayChange::Finished { id, outcome }
            if trial.id == Some(id) || (trial.id.is_none() && id != trial.previous_id) =>
        {
            update_generation_state(state, |generation| {
                let color = &mut generation.display_color;
                color.trial = None;
                if outcome == DisplayChangeOutcome::SaveFailed {
                    color.save_failed_id = id;
                }
                if outcome == DisplayChangeOutcome::Kept {
                    color.session_profiles = trial.session;
                    color.temporary = trial.temporary;
                    color.draft = None;
                    color.draft_session_profiles = None;
                    color.draft_override = None;
                    color.notice = None;
                } else if outcome == DisplayChangeOutcome::Reverted && !color.staged() {
                    // Settings asked, and the person turned it down: nothing is left to say.
                    color.notice = None;
                } else {
                    // Live rollback and durable compensation are separate.
                    // Keep the unsaved draft for the next intentional Apply;
                    // neither this outcome nor a failed flush proves disk state.
                    color.notice = Some(if outcome == DisplayChangeOutcome::SaveFailed {
                        ui_static("Saving failed. Check live color status; saved choices may be uncertain.")
                    } else {
                        ui_static("The color change was not kept. Check current color status before trying again.")
                    }.to_owned());
                }
            });
        }
        _ => {}
    }
}

// A declaration is immutable between configuration changes. In the shared
// LUT representation equality also recognizes the same curve allocation;
// ordinary painting and Clock/pointer events reuse this bounded semantic hash.
fn cached_color_identity(declaration: &OutputColorDeclaration) -> OutputColorPipelineIdentity {
    DISPLAY_COLORS.with(|held| {
        let mut held = held.borrow_mut();
        if let Some(cached) = held
            .identities
            .iter()
            .find(|cached| cached.declaration.same_pixel_math(declaration))
        {
            return cached.identity.clone();
        }
        let identity = declaration.pipeline_identity();
        #[cfg(test)]
        if matches!(identity, OutputColorPipelineIdentity::Transform { .. }) {
            held.identity_hashes += 1;
        }
        held.identities
            .retain(|cached| cached.declaration.target.name != declaration.target.name);
        if held.identities.len() >= MAX_OUTPUT_COLOR_DECLARATIONS {
            held.identities.remove(0);
        }
        held.identities.push(CachedColorIdentity {
            declaration: declaration.clone(),
            identity: identity.clone(),
        });
        identity
    })
}

pub(super) fn color_application_label(
    state: &DesktopState,
    display: Option<&DesktopDisplay>,
) -> String {
    use seeddesk_core::desktop_protocol::OutputColorUnavailableReason;
    let Some(display) = display else {
        return ui_static("No monitor selected").to_owned();
    };
    let Some(target) = display.physical_target() else {
        return ui_static("Application status unavailable").to_owned();
    };
    let declaration = state
        .appearance
        .output_colors
        .iter()
        .find(|declaration| declaration.target == target);
    let wanted = declaration
        .map(cached_color_identity)
        .unwrap_or(OutputColorPipelineIdentity::Unadjusted);
    let observation = display.output_color.as_ref();
    let retained_and_presented = declaration.is_some()
        && observation.is_some_and(|observation| {
            observation.unavailable.is_none() && observation.presented.as_ref() == Some(&wanted)
        });
    if let Some(reason) = observation.and_then(|observation| observation.unavailable.as_ref()) {
        return match reason {
            OutputColorUnavailableReason::UnsupportedRenderer => {
                ui_static("Color adjustment is unsupported by this renderer")
            }
            OutputColorUnavailableReason::ResourceLimit => {
                ui_static("Color resources are unavailable; application is not confirmed")
            }
            OutputColorUnavailableReason::PreparationFailed => {
                ui_static("Color preparation failed; application is not confirmed")
            }
            OutputColorUnavailableReason::ApplicationFailed => {
                ui_static("Color application failed; check the display")
            }
            OutputColorUnavailableReason::StaleTarget => {
                ui_static("The monitor changed; color application is unavailable")
            }
            OutputColorUnavailableReason::HardwareStateUnknown => {
                ui_static("Hardware state is unknown; application is unavailable")
            }
        }
        .to_owned();
    }
    let reference = persistent_state(state)
        .display_color
        .profile_for(&target)
        .map(str::to_owned)
        .or_else(|| {
            generation_state(state)
                .display_color
                .session_profiles
                .iter()
                .find(|binding| binding.target == target)
                .map(|binding| binding.profile.clone())
        });
    if reference.as_ref().is_some_and(|reference| {
        DISPLAY_COLORS.with(|held| !held.borrow().profiles.contains_key(reference))
    }) {
        return if retained_and_presented {
            ui_static("Assigned profile unavailable; previous confirmed settings remain")
        } else {
            ui_static("Assigned profile unavailable; color adjustment is not confirmed")
        }
        .to_owned();
    }
    let Some(observation) = observation else {
        return ui_static("Application status unavailable").to_owned();
    };
    if observation.presented.as_ref() == Some(&wanted) {
        ui_static("Current color settings were presented").to_owned()
    } else if observation.prepared.as_ref() == Some(&wanted) {
        ui_static("Color settings are prepared; presentation is not confirmed").to_owned()
    } else {
        ui_static("Color application is not confirmed").to_owned()
    }
}

#[cfg(test)]
pub(super) fn color_identity_hashes_for_test() -> u64 {
    DISPLAY_COLORS.with(|held| held.borrow().identity_hashes)
}

#[cfg(test)]
pub(super) fn hold_color_job_for_test(job: ProfileJob) {
    DISPLAY_COLORS.with(|held| held.borrow_mut().job = Some(job));
}
#[cfg(test)]
pub(super) fn color_job_token_for_test() -> Option<u64> {
    DISPLAY_COLORS.with(|held| held.borrow().job.as_ref().map(|job| job.token))
}
#[cfg(test)]
pub(super) fn finish_color_job_for_test() {
    DISPLAY_COLORS.with(|held| {
        let mut held = held.borrow_mut();
        if let Some(job) = &mut held.job {
            job.join_for_test();
        }
        held.job = None;
    });
}

pub(super) fn forget_absent_color_profiles(state: &mut DesktopState) {
    if !color_controls_ready(state) {
        return;
    }
    let mut draft = color_preferences_for_ui(state);
    draft.profiles.retain(|binding| {
        state
            .displays
            .iter()
            .filter_map(DesktopDisplay::physical_target)
            .any(|target| {
                target.name == binding.connector
                    && target.monitor_fingerprint.as_ref() == Some(&binding.monitor_fingerprint)
            })
    });
    update_generation_state(state, |generation| {
        generation.display_color.draft = Some(draft);
        generation.display_color.notice = Some(ui_static("Absent monitor assignments removed from the draft. Apply and Keep before importing another profile.").to_owned());
    });
}

/// A read owned by the predecessor cannot publish into this generation.
/// Keep completed drafts/references and any open authenticated file question,
/// but turn an interrupted chosen-file read into a retriable notice.
pub(super) fn restore_color_policy(state: &mut DesktopState) {
    if !generation_state(state).display_color.import_busy {
        return;
    }
    DISPLAY_COLORS.with(|held| {
        let mut held = held.borrow_mut();
        if let Some(job) = &held.job {
            job.cancel();
        }
        held.wanted = None;
    });
    update_generation_state(state, |generation| {
        let color = &mut generation.display_color;
        color.import_token = color.import_token.wrapping_add(1);
        color.import_busy = false;
        color.import_target = None;
        color.import_for_settings = false;
        color.notice = Some(ui_static("The profile read was interrupted by desktop reload. Import it again; your accepted settings are unchanged.").to_owned());
    });
}

pub(super) fn color_live_configuration_confirmed(state: &DesktopState) -> bool {
    !state.displays.is_empty()
        && state.displays.iter().all(|display| {
            let Some(target) = display.physical_target() else {
                return false;
            };
            let Some(observation) = &display.output_color else {
                return false;
            };
            let wanted = state
                .appearance
                .output_colors
                .iter()
                .find(|declaration| declaration.target == target)
                .map(cached_color_identity)
                .unwrap_or(OutputColorPipelineIdentity::Unadjusted);
            observation.unavailable.is_none() && observation.presented.as_ref() == Some(&wanted)
        })
}
