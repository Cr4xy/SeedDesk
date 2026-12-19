//! The published canonical runtime which a whole-session restart need not carry.

use super::*;
use crate::events::mpsc;
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use std::{
    fs::OpenOptions, io::Read, os::unix::fs::OpenOptionsExt, path::Path, process::Command, thread,
    time::Duration,
};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CanonicalReload {
    pub candidate_id: String,
    pub build_id: String,
}

#[derive(Clone, Default)]
pub struct CanonicalReloadInputs {
    epoch: u64,
    cached: Option<CanonicalReload>,
    activated: Option<(CanonicalReload, String)>,
    compatible: Option<(String, String, bool)>,
}

pub struct CanonicalReloadProbe {
    epoch: u64,
    cached: Option<CanonicalReload>,
    compatible: Option<(String, String, bool)>,
    available: Option<CanonicalReload>,
}

#[derive(Default)]
pub struct CanonicalReloadState {
    inputs: CanonicalReloadInputs,
    pub available: Option<CanonicalReload>,
    pub last_error: Option<String>,
    request: Option<mpsc::Receiver<Result<(CanonicalReload, String), String>>>,
}

impl CanonicalReloadState {
    pub fn inputs(&self) -> CanonicalReloadInputs {
        self.inputs.clone()
    }

    pub fn apply(&mut self, probe: CanonicalReloadProbe) {
        // A pass started before a press cannot put back the control that
        // press just fulfilled, or change its target while it runs.
        if probe.epoch == self.inputs.epoch {
            self.inputs.cached = probe.cached;
            self.inputs.compatible = probe.compatible;
            self.available = probe.available;
            self.last_error = None;
        }
    }

    pub fn pending(&self) -> bool {
        self.request.is_some()
    }

    pub fn start(&mut self, project: std::path::PathBuf) -> Result<()> {
        ensure!(!self.pending(), "A SeedDesk reload is already running.");
        let target = self
            .available
            .clone()
            .context("No published SeedDesk update is waiting to reload.")?;
        let (sender, receiver) = mpsc::channel();
        thread::Builder::new()
            .name("mutator-canonical-reload".into())
            .spawn(move || {
                let outcome = reload_canonical(&project, &target)
                    .map(|token| (target, token))
                    .map_err(|error| format!("{error:#}"));
                let _ = sender.send(outcome);
            })
            .context("start the SeedDesk reload")?;
        self.inputs.epoch += 1;
        self.request = Some(receiver);
        Ok(())
    }

    pub fn poll(&mut self) -> Option<Result<(), String>> {
        let answer = match self.request.as_ref()?.try_recv() {
            Ok(answer) => answer,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err("The SeedDesk reload worker ended without a result.".into())
            }
        };
        self.request = None;
        self.inputs.epoch += 1;
        Some(answer.map(|(target, token)| {
            self.available = None;
            self.inputs.activated = Some((target, token));
        }))
    }
}

const CANONICAL_INSPECTION_TIMEOUT: Duration = Duration::from_secs(120);

fn canonical_identity(controller: &Path) -> Result<CanonicalReload> {
    // The controller reads the published app catalog in a Bubblewrap sandbox
    // of its own, which needs a `/proc` of the PID namespace it is started in.
    let output = crate::command_stdout_with_own_proc(
        Command::new(controller).arg("canonical-bundle"),
        "read the published canonical runtime",
        CANONICAL_INSPECTION_TIMEOUT,
        crate::AuxiliaryDescriptors::default(),
    )?;
    let identity: CanonicalReload =
        serde_json::from_str(&output).context("read the canonical runtime's identity")?;
    ensure!(
        identity.candidate_id.len() == 64
            && identity
                .candidate_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "The published SeedDesk version has an invalid identity."
    );
    ensure!(
        build_id_commit(&identity.build_id).is_some(),
        "The published SeedDesk version has no source commit."
    );
    Ok(identity)
}

/// Read the tiny publication pointer every pass; inspect and validate the
/// complete bundle through the existing controller only when it changes.
fn published_canonical(inputs: &CanonicalReloadInputs) -> Result<CanonicalReload> {
    let layout = seeddesk_core::locations::RuntimeLocations::from_session()?;
    let path = layout.resolve(seeddesk_core::locations::CANONICAL_GENERATION_PATH);
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= 128,
        "The canonical publication is not one version identity."
    );
    let mut pointer = String::new();
    file.take(129).read_to_string(&mut pointer)?;
    if let Some(cached) = &inputs.cached {
        if pointer.trim() == cached.candidate_id {
            return Ok(cached.clone());
        }
    }
    canonical_identity(&crate::trusted_controller()?)
}

pub fn probe_canonical_reload(
    project: &Path,
    broker: &str,
    inputs: CanonicalReloadInputs,
) -> Result<CanonicalReloadProbe> {
    let canonical = published_canonical(&inputs)?;
    let mut answer = CanonicalReloadProbe {
        epoch: inputs.epoch,
        cached: Some(canonical.clone()),
        compatible: inputs.compatible.clone(),
        available: None,
    };
    // A successful press has exact live evidence, even before the next
    // performance snapshot. It must disappear immediately and stay gone.
    if let Some((activated, token)) = &inputs.activated {
        if activated == &canonical
            && probe_preview_activation(&canonical.candidate_id, token)?
                == PreviewActivationProbe::Active
        {
            return Ok(answer);
        }
    }
    let layout = seeddesk_core::locations::RuntimeLocations::from_session()?;
    let Some(running) = read_performance_record_identity(
        &layout.resolve(seeddesk_core::locations::PERFORMANCE_DIRECTORY),
    )?
    else {
        return Ok(answer);
    };
    let compatible = match &inputs.compatible {
        Some((known_broker, candidate, compatible))
            if known_broker == broker && candidate == &canonical.candidate_id =>
        {
            *compatible
        }
        _ => stable_paths_between(
            project,
            build_id_commit(broker).context("read the running broker's commit")?,
            build_id_commit(&canonical.build_id).context("read the canonical runtime's commit")?,
        )?
        .is_empty(),
    };
    answer.compatible = Some((
        broker.to_owned(),
        canonical.candidate_id.clone(),
        compatible,
    ));
    if canonical_reload_needed(
        project,
        broker,
        &canonical,
        &running,
        crate::now_unix_ms() / 1000,
        Some(compatible),
    )? {
        answer.available = Some(canonical);
    }
    Ok(answer)
}

fn canonical_reload_needed(
    project: &Path,
    broker: &str,
    canonical: &CanonicalReload,
    running: &PerformanceRecordIdentity,
    now: u64,
    compatible: Option<bool>,
) -> Result<bool> {
    if running.broker_build_id != broker
        || now
            > running
                .captured_unix_seconds
                .saturating_add(MAX_PERFORMANCE_SNAPSHOT_AGE_SECONDS)
    {
        return Ok(false);
    }
    let Some(running_oid) = build_id_commit(&running.generation_build_id) else {
        return Ok(false);
    };
    let target_oid =
        build_id_commit(&canonical.build_id).context("read the canonical runtime's commit")?;
    let loaded =
        running.generation_candidate_id.as_deref() == Some(canonical.candidate_id.as_str());
    let newer_generation_contains_target = running_oid != target_oid
        && crate::checkout_git_status(
            project,
            &["merge-base", "--is-ancestor", target_oid, running_oid],
            "check whether the loaded desktop already contains canonical",
        )?;
    if loaded || newer_generation_contains_target {
        return Ok(false);
    }
    if let Some(compatible) = compatible {
        return Ok(compatible);
    }
    Ok(stable_paths_between(
        project,
        build_id_commit(broker).context("read the running broker's commit")?,
        target_oid,
    )?
    .is_empty())
}

fn reload_canonical(project: &Path, expected: &CanonicalReload) -> Result<String> {
    let controller = crate::trusted_controller()?;
    ensure!(canonical_identity(&controller)? == *expected, "A newer canonical version was published. Wait for the Reload SeedDesk button to update, then press it again.");
    let root_work = seeddesk_core::root_work::read(project)?;
    ensure!(
        root_work.restart_blocked().is_none(),
        "{}",
        root_work.reason
    );
    let broker = probe_broker_identity()?;
    let broker_oid = build_id_commit(&broker).context("read the running SeedDesk version")?;
    let head = crate::checkout_git_stdout(
        project,
        &["rev-parse", "HEAD"],
        "recheck canonical before reloading",
    )?;
    ensure!(
        stable_paths_between(project, broker_oid, head.trim())?.is_empty()
            && stable_paths_between(
                project,
                broker_oid,
                build_id_commit(&expected.build_id)
                    .context("read the requested SeedDesk version")?
            )?
            .is_empty(),
        "This update now needs Restart SeedDesk. Wait for the title bar to update."
    );
    // The generic bundle transaction performs the same validated generation
    // and app-registry replacement used by canonical reload; no publication,
    // preview preparation, app restart or privileged installation happens here.
    Ok(activate_preview(&controller, &expected.candidate_id, &expected.build_id)?.token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::{run_git, test_repository};

    #[test]
    fn reload_follows_published_runtime_without_undoing_a_newer_preview() {
        seeddesk_test_seal::seal_test!();
        let (_temporary, repository) = test_repository();
        let head = || {
            crate::checkout_git_stdout(&repository, &["rev-parse", "HEAD"], "read fixture head")
                .unwrap()
                .trim()
                .to_owned()
        };
        let broker = head();
        seeddesk_atomic_file::write(
            repository.join("crates/seeddesk-desktop/src/main.rs"),
            "fn main() { /* updated desktop */ }\n",
        )
        .unwrap();
        run_git(&repository, &["add", "."]);
        run_git(&repository, &["commit", "-qm", "desktop update"]);
        let canonical = CanonicalReload {
            candidate_id: "a".repeat(64),
            build_id: head(),
        };
        let mut running = PerformanceRecordIdentity {
            broker_build_id: broker.clone(),
            generation_build_id: broker.clone(),
            generation_candidate_id: Some("b".repeat(64)),
            captured_unix_seconds: 100,
            run_id: None,
            session_uptime_seconds: None,
        };
        assert!(
            canonical_reload_needed(&repository, &broker, &canonical, &running, 100, None).unwrap()
        );
        // A documentation landing carries the existing runtime, so its new
        // source HEAD must not create another reload of that same runtime.
        running.generation_build_id = canonical.build_id.clone();
        running.generation_candidate_id = Some(canonical.candidate_id.clone());
        seeddesk_atomic_file::write(repository.join("README.md"), "new documentation\n").unwrap();
        run_git(&repository, &["add", "."]);
        run_git(&repository, &["commit", "-qm", "documentation"]);
        assert!(
            !canonical_reload_needed(&repository, &broker, &canonical, &running, 100, None)
                .unwrap()
        );
        // Equal source commits can still carry different app payloads.
        running.generation_candidate_id = Some("c".repeat(64));
        assert!(
            canonical_reload_needed(&repository, &broker, &canonical, &running, 100, None).unwrap()
        );
        // A loaded preview built on canonical already has that work.
        running.generation_build_id = head();
        assert!(
            !canonical_reload_needed(&repository, &broker, &canonical, &running, 100, None)
                .unwrap()
        );
        running.generation_build_id = broker.clone();
        assert!(
            !canonical_reload_needed(&repository, &broker, &canonical, &running, 401, None)
                .unwrap()
        );
        running.broker_build_id = "0".repeat(40);
        assert!(
            !canonical_reload_needed(&repository, &broker, &canonical, &running, 100, None)
                .unwrap()
        );
        running.broker_build_id = broker.clone();
        seeddesk_atomic_file::write(repository.join("src/compositor.rs"), "// new broker\n")
            .unwrap();
        run_git(&repository, &["add", "."]);
        run_git(&repository, &["commit", "-qm", "broker update"]);
        let stable = CanonicalReload {
            build_id: head(),
            ..canonical
        };
        assert!(
            !canonical_reload_needed(&repository, &broker, &stable, &running, 100, None).unwrap()
        );
    }

    /// Guards against Bubblewrap failing /proc/<child>/ns lookups in canonical_identity when /proc
    /// is not the child's own namespace, which would fail bundle inspection on every pass without
    /// caching.
    #[test]
    fn the_canonical_inspection_gives_the_controller_a_proc_of_its_own() {
        let temporary = tempfile::tempdir().unwrap();
        let controller = temporary.path().join("stand-in-controller");
        let published = CanonicalReload {
            candidate_id: "a".repeat(64),
            build_id: "b".repeat(40),
        };
        let answer = serde_json::json!({
            "candidate_id": published.candidate_id,
            "build_id": published.build_id,
        });
        seeddesk_test_seal::descriptors::write_executable(
            &controller,
            format!(
                "#!/bin/sh\nset -eu\n[ \"$1\" = canonical-bundle ]\n\
                 read -r listed _ </proc/self/stat\n\
                 if [ \"$listed\" != \"$$\" ]; then\n\
                 printf 'stand-in: /proc lists %s where this process is %s\\n' \"$listed\" \"$$\" >&2\n\
                 exit 1\nfi\n\
                 printf '%s\\n' '{answer}'\n"
            )
            .as_bytes(),
        )
        .unwrap();
        let identity = canonical_identity(&controller).unwrap_or_else(|error| {
            panic!("the controller must be started with a /proc of its own: {error:#}")
        });
        assert_eq!(identity, published);
    }

    #[test]
    fn reload_completion_clears_the_control_and_fences_older_probe_answers() {
        seeddesk_test_seal::seal_test!();
        let target = CanonicalReload {
            candidate_id: "a".repeat(64),
            build_id: "b".repeat(40),
        };
        let mut state = CanonicalReloadState::default();
        state.apply(CanonicalReloadProbe {
            epoch: 0,
            cached: Some(target.clone()),
            compatible: None,
            available: Some(target.clone()),
        });
        let (sender, receiver) = mpsc::channel();
        state.request = Some(receiver);
        state.inputs.epoch = 1;
        assert!(state.pending());
        assert!(state.poll().is_none());
        sender
            .send(Ok((target.clone(), "activation-token".into())))
            .unwrap();
        assert!(state.poll().unwrap().is_ok());
        assert!(!state.pending());
        assert!(state.available.is_none());
        state.apply(CanonicalReloadProbe {
            epoch: 0,
            cached: Some(target.clone()),
            compatible: None,
            available: Some(target.clone()),
        });
        assert!(
            state.available.is_none(),
            "a pass from before the reload cannot restore its button"
        );
        assert_eq!(state.inputs.activated.as_ref().unwrap().0, target);
        let (sender, receiver) = mpsc::channel();
        state.request = Some(receiver);
        sender.send(Err("reload refused".into())).unwrap();
        assert_eq!(state.poll(), Some(Err("reload refused".into())));
        assert!(!state.pending());
    }
}
