//! Generation admission after native auth, separate from preferences; CurrentSource comes only from
//! the accepted generation's catalog and can never be constructed from notification/window/restored
//! strings. Descriptors must be re-checked against CurrentSource on every operation and click; this
//! leaf reads no files and retains no policy.

use anyhow::{ensure, Result};
use seeddesk_core::{
    desktop_protocol::{
        DesktopApplicationInstance, DesktopServiceOrigin, DesktopServiceRequestSource,
    },
    launch_image::{
        ApplicationRecipeRevision, AuthenticatedImage, ExpectedImage, LaunchImageDeclaration,
    },
    process_facts::ProcessReference,
};

use super::{
    lifetime::{ActivationBinding, LiveRoute, RetainedScope},
    wire::RouteIdentity,
};

/// Trusted current source metadata, never accepted from portal payloads or
/// deserialized as proof. Recipe fingerprinting includes the selected installed
/// entry/source revision; a process-local catalog counter is insufficient.
#[derive(Clone, Debug)]
pub struct CurrentSource {
    scope: RetainedScope,
    declaration: LaunchImageDeclaration,
    recipe_fingerprint: String,
    launch_recipes: Vec<(String, ApplicationRecipeRevision)>,
}

pub struct Ingress<'a> {
    pub source: DesktopServiceRequestSource,
    pub application_id: &'a str,
    pub application_instance: DesktopApplicationInstance,
    pub origin: &'a DesktopServiceOrigin,
    pub authenticated_relay: bool,
    pub authenticated_image: Option<&'a AuthenticatedImage>,
    pub descriptor: bool,
    pub route: &'a RouteIdentity,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdmittedSource {
    pub scope: RetainedScope,
    pub binding: ActivationBinding,
    pub route: LiveRoute,
}

impl CurrentSource {
    /// Call only with metadata selected by the accepting generation. Validation
    /// checks shape and namespace agreement; it authenticates no source itself.
    pub fn new(
        scope: RetainedScope,
        declaration: LaunchImageDeclaration,
        recipe_fingerprint: String,
        launch_recipes: Vec<(String, ApplicationRecipeRevision)>,
    ) -> Result<Self> {
        scope.validate()?;
        declaration.validate()?;
        ensure!(
            matches!((&scope, &declaration.expected),
            (RetainedScope::Registered(id), ExpectedImage::Registered { application_id, revision: Some(_), .. })
                if id == application_id)
                || matches!(
                    (&scope, &declaration.expected),
                    (
                        RetainedScope::Installed(_),
                        ExpectedImage::System {
                            revision: Some(_),
                            ..
                        }
                    )
                ),
            "source and declared image namespaces differ"
        );
        ensure!(
            recipe_fingerprint.len() == 64
                && recipe_fingerprint
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
            "invalid source recipe fingerprint"
        );
        ensure!(
            !launch_recipes.is_empty() && launch_recipes.len() <= 4,
            "invalid source launch recipe count"
        );
        for (id, _) in &launch_recipes {
            ExpectedImage::Registered {
                application_id: id.clone(),
                revision: None,
            }
            .validate()?;
        }
        ensure!(
            launch_recipes
                .iter()
                .enumerate()
                .all(|(index, (id, _))| !launch_recipes[..index]
                    .iter()
                    .any(|(earlier, _)| earlier == id)),
            "duplicate source launch recipe"
        );
        Ok(Self {
            scope,
            declaration,
            recipe_fingerprint,
            launch_recipes,
        })
    }

    pub fn source_key(&self) -> &str {
        &self.declaration.source_key
    }

    /// Expected metadata for one current accepted launcher. This does not
    /// authenticate a caller or turn a reconstructed fact into evidence.
    pub fn launch_recipe(&self, application_id: &str) -> Option<&ApplicationRecipeRevision> {
        self.launch_recipes
            .iter()
            .find_map(|(id, recipe)| (id == application_id).then_some(recipe))
    }

    /// This yields metadata for the existing archive. Preference admission and
    /// DND/privacy decisions still belong to its one shared policy owner.
    pub fn admit(&self, ingress: &Ingress<'_>) -> Option<AdmittedSource> {
        if !matches!(ingress.source, DesktopServiceRequestSource::Application)
            || !ingress.authenticated_relay
            || ingress.descriptor
            || !self
                .launch_recipes
                .iter()
                .any(|(id, _)| id == ingress.application_id)
            || !ingress.origin.is_bounded()
        {
            return None;
        }
        ingress.route.validate().ok()?;
        let DesktopApplicationInstance::Launch { serial } = ingress.application_instance else {
            return None;
        };
        if serial == 0 {
            return None;
        }
        let image = ingress.authenticated_image?;
        image.validate().ok()?;
        let caller = ingress.origin.delegated.as_ref()?;
        let helper = ProcessReference {
            pid: ingress.origin.peer.pid,
            start_ticks: ingress.origin.peer.start_ticks,
        };
        if helper.pid == 0 || helper.start_ticks == 0 {
            return None;
        }
        if image.subject != ingress.route.caller
            || caller.pid != image.subject.pid
            || caller.start_ticks != image.subject.start_ticks
        {
            return None;
        }
        if !self.launch_recipes.iter().any(|(id, recipe)| {
            id == ingress.application_id && image.launch_recipe.as_ref() == Some(recipe)
        }) {
            return None;
        }
        let binding = self.binding(image)?;
        let route = LiveRoute {
            // Stable broker launch serials cannot collide across private buses
            // within a session. The helper UUID additionally fences its restarts.
            bus_instance: format!("{serial:032x}"),
            service_instance: ingress.route.service_instance.clone(),
            sender: ingress.route.sender.clone(),
            caller: image.subject,
            helper_instance: ingress.route.service_instance.clone(),
            helper,
        };
        route.validate().ok()?;
        Some(AdmittedSource {
            scope: self.scope.clone(),
            binding,
            route,
        })
    }

    /// Checks the current prepared source and expected byte revision. The
    /// caller must already establish that this is a broker-authenticated fact.
    pub fn binding(&self, image: &AuthenticatedImage) -> Option<ActivationBinding> {
        image.validate().ok()?;
        if image.source_key != self.source_key()
            || !self
                .launch_recipes
                .iter()
                .any(|(_, recipe)| image.launch_recipe.as_ref() == Some(recipe))
        {
            return None;
        }
        let binding = match (&self.scope, &self.declaration.expected) {
            (
                RetainedScope::Registered(id),
                ExpectedImage::Registered {
                    revision: Some(expected),
                    ..
                },
            ) if expected == &image.revision => ActivationBinding::Registered {
                application_id: id.clone(),
                recipe_fingerprint: self.recipe_fingerprint.clone(),
                image_revision: image.revision.clone(),
            },
            (
                RetainedScope::Installed(id),
                ExpectedImage::System {
                    revision: Some(revision),
                    ..
                },
            ) if revision == &image.revision => ActivationBinding::Installed {
                desktop_id: id.clone(),
                recipe_fingerprint: self.recipe_fingerprint.clone(),
                image_revision: image.revision.clone(),
            },
            _ => return None,
        };
        binding.validate().ok()?;
        Some(binding)
    }

    /// The prepared current source always pins a revision, including registered
    /// native payloads. A launch declaration without an expected revision can
    /// select an image, but cannot establish a current activation binding.
    pub fn accepts_retained_binding(&self, binding: &ActivationBinding) -> bool {
        binding.validate().is_ok()
            && binding.matches_scope(&self.scope)
            && binding.recipe_fingerprint() == self.recipe_fingerprint
            && match &self.declaration.expected {
                ExpectedImage::Registered {
                    revision: Some(current),
                    ..
                } => current == binding.image_revision(),
                ExpectedImage::Registered { revision: None, .. } => false,
                ExpectedImage::System {
                    revision: Some(revision),
                    ..
                } => revision == binding.image_revision(),
                ExpectedImage::System { revision: None, .. } => false,
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_core::{desktop_protocol::DesktopServiceProcess, launch_image::ImageRevision};

    fn revision(value: char) -> ImageRevision {
        value.to_string().repeat(64).parse().unwrap()
    }
    fn current(installed: bool) -> CurrentSource {
        CurrentSource::new(
            if installed {
                RetainedScope::Installed("org.example.Reader".into())
            } else {
                RetainedScope::Registered("reader".into())
            },
            LaunchImageDeclaration {
                source_key: if installed {
                    "desktop:org.example.Reader".into()
                } else {
                    "catalog:reader".into()
                },
                expected: if installed {
                    ExpectedImage::System {
                        executable: "/usr/bin/example-reader".into(),
                        revision: Some(revision('a')),
                    }
                } else {
                    ExpectedImage::Registered {
                        application_id: "reader".into(),
                        revision: Some(revision('a')),
                    }
                },
            },
            "b".repeat(64),
            vec![("reader-launch".into(), "f".repeat(64).parse().unwrap())],
        )
        .unwrap()
    }
    fn origin() -> DesktopServiceOrigin {
        DesktopServiceOrigin {
            installed_program: Default::default(),
            confined_application: None,
            peer: DesktopServiceProcess {
                pid: 11,
                start_ticks: 101,
                program: "/helper".into(),
            },
            delegated: Some(DesktopServiceProcess {
                pid: 12,
                start_ticks: 102,
                program: "/client".into(),
            }),
            bus_application_id: Some("reader-launch".into()),
            service_context: Default::default(),
        }
    }
    fn image(current: &CurrentSource) -> AuthenticatedImage {
        AuthenticatedImage {
            source_key: current.source_key().into(),
            revision: revision('a'),
            launch_recipe: Some("f".repeat(64).parse().unwrap()),
            device: 1,
            inode: 2,
            subject: ProcessReference {
                pid: 12,
                start_ticks: 102,
            },
        }
    }
    fn route() -> RouteIdentity {
        RouteIdentity {
            service_instance: "c".repeat(32),
            sender: ":1.7".into(),
            caller: ProcessReference {
                pid: 12,
                start_ticks: 102,
            },
        }
    }
    fn ingress<'a>(
        origin: &'a DesktopServiceOrigin,
        image: &'a AuthenticatedImage,
        route: &'a RouteIdentity,
    ) -> Ingress<'a> {
        Ingress {
            source: DesktopServiceRequestSource::Application,
            application_id: "reader-launch",
            application_instance: DesktopApplicationInstance::Launch { serial: 5 },
            origin,
            authenticated_relay: true,
            authenticated_image: Some(image),
            descriptor: false,
            route,
        }
    }

    #[test]
    fn admission_requires_authenticated_image_exact_route_and_application_launch() {
        for installed in [false, true] {
            let source = current(installed);
            let origin = origin();
            let image = image(&source);
            let route = route();
            let mut input = ingress(&origin, &image, &route);
            let admitted = source.admit(&input).unwrap();
            assert_eq!(admitted.scope, source.scope);
            assert_eq!(admitted.route.helper.pid, 11);
            assert_eq!(admitted.route.caller, route.caller);
            assert_eq!(admitted.route.bus_instance, format!("{:032x}", 5));
            input.authenticated_relay = false;
            assert!(source.admit(&input).is_none());
            input.authenticated_relay = true;
            input.authenticated_image = None;
            assert!(source.admit(&input).is_none());
            input.authenticated_image = Some(&image);
            input.descriptor = true;
            assert!(source.admit(&input).is_none());
            input.descriptor = false;
            input.source = DesktopServiceRequestSource::ActiveDesktop;
            assert!(source.admit(&input).is_none());
            input.source = DesktopServiceRequestSource::Application;
            input.application_id = "different-launch";
            assert!(source.admit(&input).is_none());
            input.application_id = "reader-launch";
            input.application_instance = DesktopApplicationInstance::Process {
                pid: 12,
                start_ticks: 102,
            };
            assert!(source.admit(&input).is_none());
        }
    }

    #[test]
    fn source_scope_and_birth_claims_cannot_replace_independent_authentication() {
        let source = current(true);
        let mut origin = origin();
        let image = image(&source);
        let mut route = route();
        route.caller.start_ticks += 1;
        assert!(source.admit(&ingress(&origin, &image, &route)).is_none());
        route.caller = image.subject;
        origin.delegated.as_mut().unwrap().start_ticks += 1;
        assert!(source.admit(&ingress(&origin, &image, &route)).is_none());
        origin.delegated = None;
        assert!(source.admit(&ingress(&origin, &image, &route)).is_none());
        origin = self::origin();
        origin.peer.start_ticks = 0;
        assert!(source.admit(&ingress(&origin, &image, &route)).is_none());
        let mut foreign = image.clone();
        foreign.source_key = "desktop:org.example.Other".into();
        assert!(source.binding(&foreign).is_none());
        foreign = image;
        foreign.revision = revision('d');
        assert!(source.binding(&foreign).is_none());
    }

    #[test]
    fn changed_installation_recipe_or_image_invalidates_retained_activation_binding() {
        for installed in [false, true] {
            let source = current(installed);
            let image = image(&source);
            let binding = source.binding(&image).unwrap();
            assert!(source.accepts_retained_binding(&binding));
            let mut changed = source.clone();
            changed.recipe_fingerprint = "d".repeat(64);
            assert!(!changed.accepts_retained_binding(&binding));
            let mut changed = source.clone();
            changed.declaration.expected = match &source.declaration.expected {
                ExpectedImage::Registered { application_id, .. } => ExpectedImage::Registered {
                    application_id: application_id.clone(),
                    revision: Some(revision('e')),
                },
                ExpectedImage::System { executable, .. } => ExpectedImage::System {
                    executable: executable.clone(),
                    revision: Some(revision('e')),
                },
            };
            assert!(!changed.accepts_retained_binding(&binding));
            assert!(
                source.accepts_retained_binding(&binding),
                "rejected candidate leaves accepting source unchanged"
            );
        }
    }

    #[test]
    fn an_old_launch_recipe_cannot_acquire_the_current_source_binding() {
        for installed in [false, true] {
            let source = current(installed);
            let original = image(&source);
            let origin = origin();
            let route = route();
            let binding = source.binding(&original).unwrap();
            let mut changed = source.clone();
            changed.recipe_fingerprint = "d".repeat(64);
            changed.launch_recipes[0].1 = "e".repeat(64).parse().unwrap();
            assert!(changed.binding(&original).is_none());
            assert!(changed
                .admit(&ingress(&origin, &original, &route))
                .is_none());
            assert!(!changed.accepts_retained_binding(&binding));
            assert!(source.admit(&ingress(&origin, &original, &route)).is_some());
            let mut missing = original.clone();
            missing.launch_recipe = None;
            assert!(source.binding(&missing).is_none());
            let mut new = original.clone();
            new.launch_recipe = Some(changed.launch_recipes[0].1.clone());
            assert!(changed.admit(&ingress(&origin, &new, &route)).is_some());
            // Even an otherwise accepted revision must name this actual
            // launcher, not another member of the current allowed set.
            changed
                .launch_recipes
                .push(("other-launch".into(), "f".repeat(64).parse().unwrap()));
            assert!(changed
                .admit(&ingress(&origin, &original, &route))
                .is_none());
        }
    }

    #[test]
    fn prepared_source_shapes_are_bounded_and_namespace_matched() {
        let source = current(true);
        let mut unspecified_system = source.declaration.clone();
        let ExpectedImage::System { revision, .. } = &mut unspecified_system.expected else {
            unreachable!();
        };
        *revision = None;
        assert!(
            CurrentSource::new(
                source.scope.clone(),
                unspecified_system,
                source.recipe_fingerprint.clone(),
                source.launch_recipes.clone()
            )
            .is_err(),
            "an initial launch declaration cannot approve retained activation"
        );
        let registered = current(false);
        let mut unspecified = registered.declaration;
        unspecified.expected = ExpectedImage::Registered {
            application_id: "reader".into(),
            revision: None,
        };
        assert!(CurrentSource::new(
            registered.scope,
            unspecified,
            registered.recipe_fingerprint,
            registered.launch_recipes
        )
        .is_err());
        assert!(CurrentSource::new(
            RetainedScope::Registered("reader".into()),
            source.declaration.clone(),
            source.recipe_fingerprint.clone(),
            source.launch_recipes.clone()
        )
        .is_err());
        for ids in [
            vec![],
            vec![
                "reader".into(),
                "a".into(),
                "b".into(),
                "c".into(),
                "d".into(),
            ],
            vec!["reader".into(); 2],
            vec!["../reader".into()],
        ] {
            assert!(CurrentSource::new(
                source.scope.clone(),
                source.declaration.clone(),
                source.recipe_fingerprint.clone(),
                ids.into_iter()
                    .map(|id| (id, "f".repeat(64).parse().unwrap()))
                    .collect()
            )
            .is_err());
        }
        assert!(CurrentSource::new(
            source.scope,
            source.declaration,
            "malformed".into(),
            source.launch_recipes
        )
        .is_err());
    }
}
