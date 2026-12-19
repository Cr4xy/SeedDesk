use super::*;
use seeddesk_core::{
    desktop_protocol::{
        ApplicationDisplayServer, ApplicationValue, ApplicationWorkingDirectory,
        DesktopServiceProcess,
    },
    process_facts::ProcessReference,
};
use std::collections::BTreeMap;

fn spec() -> ApplicationSpec {
    ApplicationSpec {
        id: "reader".into(),
        source: ApplicationSource::Bundled {
            artifact: "reader".into(),
        },
        launcher: None,
        arguments: vec![],
        working_directory: ApplicationWorkingDirectory::SessionHome,
        environment: BTreeMap::new(),
        display_server: ApplicationDisplayServer::Wayland,
        background: None,
    }
}
fn current() -> CurrentSource {
    CurrentSource::registered(&spec(), None, &"1".repeat(64).parse().unwrap()).unwrap()
}
struct Facts {
    origin: DesktopServiceOrigin,
    image: AuthenticatedImage,
    principal: Option<DesktopServicePrincipal>,
}
impl Facts {
    fn new(source: &CurrentSource) -> Self {
        Self {
            origin: DesktopServiceOrigin {
                installed_program: Default::default(),
                confined_application: None,
                peer: DesktopServiceProcess {
                    pid: 10,
                    start_ticks: 20,
                    program: "/descriptive/helper".into(),
                },
                delegated: Some(DesktopServiceProcess {
                    pid: 11,
                    start_ticks: 21,
                    program: "/descriptive/caller".into(),
                }),
                bus_application_id: Some("reader".into()),
                service_context: BTreeMap::from([(
                    SOURCE_CONTEXT.into(),
                    source.source.installation_key.clone(),
                )]),
            },
            image: AuthenticatedImage {
                source_key: source.declaration.source_key.clone(),
                revision: "1".repeat(64).parse().unwrap(),
                launch_recipe: Some(source.launch_recipe.clone()),
                device: 1,
                inode: 2,
                subject: ProcessReference {
                    pid: 11,
                    start_ticks: 21,
                },
            },
            principal: Some(DesktopServicePrincipal::Registered {
                application_id: "reader".into(),
            }),
        }
    }
    fn admission(&self) -> Admission<'_> {
        Admission {
            request: 1,
            source: DesktopServiceRequestSource::Application,
            application_id: "reader",
            instance: DesktopApplicationInstance::Launch { serial: 1 },
            origin: &self.origin,
            principal: self.principal.as_ref(),
            authenticated_relay: true,
            authenticated_image: Some(&self.image),
            has_descriptor: false,
            bus_epoch: "epoch-a",
            sender: ":1.2",
        }
    }
}
fn refuse(source: &CurrentSource, facts: Admission<'_>, expected: Failure) {
    assert!(matches!(source.admit(facts), Err(actual) if actual == expected));
}

#[test]
fn registered_admission_requires_original_slot_full_recipe_image_and_subject() {
    let source = current();
    let mut facts = Facts::new(&source);
    let admitted = source.admit(facts.admission()).unwrap();
    assert!(admitted.caller.runtime.owner == *source.owner());
    assert!(admitted.caller.source == *source.source());
    assert!(
        admitted.helper
            == ProcessBirth {
                pid: 10,
                start_ticks: 20
            }
    );
    facts.image.source_key = "catalog:other".into();
    refuse(&source, facts.admission(), Failure::WrongSource);
    facts = Facts::new(&source);
    facts.image.launch_recipe = None;
    refuse(&source, facts.admission(), Failure::WrongRecipe);
    let mut changed = spec();
    changed.environment.insert(
        "RECIPE_OPTION".into(),
        ApplicationValue::Literal {
            text: "changed".into(),
        },
    );
    facts.image.launch_recipe = Some(application_recipe_revision(&changed).unwrap());
    refuse(&source, facts.admission(), Failure::WrongRecipe);
    facts = Facts::new(&source);
    facts.image.revision = "2".repeat(64).parse().unwrap();
    refuse(&source, facts.admission(), Failure::WrongImage);
    facts = Facts::new(&source);
    facts.image.subject.start_ticks += 1;
    refuse(&source, facts.admission(), Failure::WrongSubject);
    facts = Facts::new(&source);
    facts.origin.delegated = None;
    refuse(&source, facts.admission(), Failure::WrongSubject);
}

#[test]
fn principal_labels_paths_and_ordinary_approval_never_replace_relay_image_proof() {
    let source = current();
    let facts = Facts::new(&source);
    let mut input = facts.admission();
    input.authenticated_relay = false;
    refuse(&source, input, Failure::UnauthenticatedRelay);
    let mut input = facts.admission();
    input.authenticated_image = None;
    refuse(&source, input, Failure::WrongImage);
    let mut input = facts.admission();
    input.source = DesktopServiceRequestSource::ActiveDesktop;
    refuse(&source, input, Failure::UnauthenticatedRelay);
    let mut input = facts.admission();
    input.has_descriptor = true;
    refuse(&source, input, Failure::UnauthenticatedRelay);
    let mut facts = Facts::new(&source);
    facts.principal = None;
    refuse(&source, facts.admission(), Failure::WrongSource);
    facts.principal = Some(DesktopServicePrincipal::Flatpak {
        application_id: "org.example.Reader".into(),
    });
    refuse(&source, facts.admission(), Failure::Unsupported);
    facts.principal = Some(DesktopServicePrincipal::Registered {
        application_id: "other".into(),
    });
    refuse(&source, facts.admission(), Failure::WrongSource);
    facts = Facts::new(&source);
    let previous = source.admit(facts.admission()).unwrap();
    // These bounded descriptions are presentation only, including a spoofed
    // sandbox-looking path. They affect neither admission nor stable ownership.
    facts.origin.peer.program = "[X-Flatpak=org.example.Reader]".into();
    facts.origin.delegated.as_mut().unwrap().program = "/another/claimed/path".into();
    assert!(source.admit(facts.admission()).unwrap().caller == previous.caller);
}

#[test]
fn logical_slot_changes_cannot_adopt_an_older_registered_launch() {
    let old = current();
    let facts = Facts::new(&old);
    let other =
        CurrentSource::registered(&spec(), Some("other-source"), &facts.image.revision).unwrap();
    refuse(&other, facts.admission(), Failure::WrongSource);
    let mut facts = Facts::new(&old);
    facts.origin.service_context.clear();
    refuse(&old, facts.admission(), Failure::WrongSource);
    facts
        .origin
        .service_context
        .insert(SOURCE_CONTEXT.into(), "1".repeat(64));
    refuse(&old, facts.admission(), Failure::WrongSource);
}

#[test]
fn registered_updates_keep_ownership_but_revoke_changed_recipe_or_image() {
    let old = current();
    let mut changed = spec();
    changed.arguments.push(ApplicationValue::Literal {
        text: "--new".into(),
    });
    let next = CurrentSource::registered(&changed, None, &"1".repeat(64).parse().unwrap()).unwrap();
    assert!(old.owner == next.owner);
    assert_eq!(old.source.installation_key, next.source.installation_key);
    assert_ne!(old.source.recipe_digest, next.source.recipe_digest);
    refuse(&next, Facts::new(&old).admission(), Failure::WrongRecipe);
    let next = CurrentSource::registered(&spec(), None, &"2".repeat(64).parse().unwrap()).unwrap();
    assert!(old.owner == next.owner);
    assert_ne!(old.source.source_revision, next.source.source_revision);
    refuse(&next, Facts::new(&old).admission(), Failure::WrongImage);
    changed = spec();
    changed.source = ApplicationSource::Bundled {
        artifact: "replacement".into(),
    };
    let next = CurrentSource::registered(&changed, None, &"1".repeat(64).parse().unwrap()).unwrap();
    assert!(old.owner != next.owner);
}

#[test]
fn runtime_incarnations_stay_separate_from_persistent_owned_identity() {
    let source = current();
    let facts = Facts::new(&source);
    let old = source.admit(facts.admission()).unwrap();
    for dimension in 0..3 {
        let mut input = facts.admission();
        match dimension {
            0 => input.bus_epoch = "epoch-b",
            1 => input.sender = ":1.3",
            _ => input.instance = DesktopApplicationInstance::Launch { serial: 2 },
        }
        let next = source.admit(input).unwrap();
        assert!(old.caller.runtime != next.caller.runtime);
        assert!(old.caller.runtime.owner == next.caller.runtime.owner);
        assert!(old.caller.source == next.caller.source);
    }
    let mut input = facts.admission();
    input.instance = DesktopApplicationInstance::Process {
        pid: 11,
        start_ticks: 21,
    };
    refuse(&source, input, Failure::InvalidRuntime);
    let mut input = facts.admission();
    input.request = 0;
    refuse(&source, input, Failure::InvalidRuntime);
    let mut input = facts.admission();
    input.sender = "spoofed";
    refuse(&source, input, Failure::InvalidRuntime);
    let mut facts = Facts::new(&source);
    facts.origin.peer.start_ticks = 0;
    refuse(&source, facts.admission(), Failure::InvalidRuntime);
}

#[test]
fn source_slot_keys_are_framed_bounded_and_never_use_generation_or_receipt_ids() {
    let source = spec();
    assert_ne!(
        registered_installation_key(&source, None).unwrap(),
        registered_installation_key(&source, Some("builtin")).unwrap()
    );
    assert!(registered_installation_key(&source, Some("")).is_err());
    assert!(registered_installation_key(&source, Some(&"x".repeat(257))).is_err());
    assert!(registered_installation_key(&source, Some("bad\nsource")).is_err());
    assert_ne!(
        hash(b"x", &[b"ab", b"c"]).unwrap(),
        hash(b"x", &[b"a", b"bc"]).unwrap()
    );
    assert!(hash(b"x", &[&vec![0; 256 * 1024]]).is_err());
}
