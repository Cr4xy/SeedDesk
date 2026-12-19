//! Background wire vocabulary and desktop-side launch recipe fingerprint.
pub use seeddesk_service_wire::background_portal_wire::*;

/// Fingerprint the complete validated default spec, including launch flags and
/// environment declarations. Runtime executable paths are resolved separately.
pub fn registered_startup_recipe_digest(
    spec: &crate::desktop_protocol::ApplicationSpec,
) -> Result<String, BackgroundValidationError> {
    use sha2::{Digest, Sha256};
    crate::desktop_protocol::validate_application_spec(spec)
        .map_err(|_| BackgroundValidationError)?;
    let bytes = serde_json::to_vec(spec).map_err(|_| BackgroundValidationError)?;
    let mut hash = Sha256::new();
    hash.update(b"seeddesk-registered-startup-recipe-v1\0");
    hash.update(bytes);
    Ok(crate::digest::hex(hash.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recipe_fingerprint_binds_the_complete_validated_spec() {
        use crate::desktop_protocol::{
            ApplicationDisplayServer, ApplicationLauncher, ApplicationSource, ApplicationSpec,
            ApplicationValue, ApplicationWorkingDirectory,
        };
        let mut spec = ApplicationSpec {
            id: "sample-app".into(),
            source: ApplicationSource::System {
                executable: "/usr/bin/sample-app".into(),
            },
            arguments: vec![],
            working_directory: ApplicationWorkingDirectory::SessionHome,
            environment: Default::default(),
            display_server: ApplicationDisplayServer::Wayland,
            background: None,
            launcher: None,
        };
        let digest = registered_startup_recipe_digest(&spec).unwrap();
        assert_eq!(digest.len(), 64);
        assert_eq!(registered_startup_recipe_digest(&spec).unwrap(), digest);
        spec.background = Some(vec![]);
        assert_ne!(registered_startup_recipe_digest(&spec).unwrap(), digest);
        spec.background = None;
        spec.arguments.push(ApplicationValue::Literal {
            text: "--new-mode".into(),
        });
        assert_ne!(registered_startup_recipe_digest(&spec).unwrap(), digest);
        spec.launcher = Some(ApplicationLauncher {
            source: ApplicationSource::Bundled {
                artifact: "holder".into(),
            },
            arguments: vec!["--".into()],
        });
        let wrapped = registered_startup_recipe_digest(&spec).unwrap();
        spec.launcher
            .as_mut()
            .unwrap()
            .arguments
            .push("--other".into());
        assert_ne!(registered_startup_recipe_digest(&spec).unwrap(), wrapped);
        spec.launcher
            .as_mut()
            .unwrap()
            .arguments
            .push("bad\nargument".into());
        assert!(registered_startup_recipe_digest(&spec).is_err());
        spec.launcher = None;
        spec.source = ApplicationSource::System {
            executable: "relative-path".into(),
        };
        assert!(registered_startup_recipe_digest(&spec).is_err());
    }
}
